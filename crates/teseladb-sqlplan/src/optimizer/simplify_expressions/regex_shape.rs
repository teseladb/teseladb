//! The shape of a regular expression, as far as the rule that turns a match into `LIKE` or `=` needs it (025
//! FR-009): literals, the anchors of the start and the end of the text, sequences, alternatives and groups. Any
//! other piece (a class, a repetition, `.`, a flag, an escape that is not a literal) is [`HirKind::Other`], and the
//! rule leaves a pattern with one as it is.
//!
//! The original reads the pattern with a third party's parser and works on its tree. This reads the same patterns
//! into a tree of the same shape for the forms the rule rewrites, merging neighbouring literals into one and
//! taking an alternative of single characters as the class it is. The engine that runs patterns is that of the node
//! (contracts/import-scope.md); this only reads their shape, and refuses what is not well formed.

/// An anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// `^`: the start of the text.
    Start,
    /// `$`: the end of the text.
    End,
}

/// The bytes of a literal, in UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Literal(pub(crate) Box<[u8]>);

/// A capturing group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Capture {
    /// What the group holds.
    pub(crate) sub: Box<Hir>,
}

/// A piece of a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HirKind {
    /// The empty pattern.
    Empty,
    /// Characters that match themselves.
    Literal(Literal),
    /// An anchor.
    Look(Look),
    /// Pieces one after another.
    Concat(Vec<Hir>),
    /// One of several pieces.
    Alternation(Vec<Hir>),
    /// A capturing group.
    Capture(Capture),
    /// Anything else.
    Other,
}

/// A pattern read into its pieces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hir {
    kind: HirKind,
}

impl Hir {
    /// What the piece is.
    pub(crate) fn kind(&self) -> &HirKind {
        &self.kind
    }

    fn new(kind: HirKind) -> Self {
        Self { kind }
    }

    fn concat(mut pieces: Vec<Hir>) -> Self {
        let mut merged: Vec<Hir> = Vec::with_capacity(pieces.len());
        for piece in pieces.drain(..) {
            match (merged.last_mut().map(|last| &mut last.kind), piece.kind) {
                (_, HirKind::Empty) => {}
                (Some(HirKind::Literal(left)), HirKind::Literal(right)) => {
                    left.0 = [left.0.as_ref(), right.0.as_ref()].concat().into_boxed_slice();
                }
                (_, HirKind::Concat(inner)) => merged.extend(inner),
                (_, kind) => merged.push(Hir::new(kind)),
            }
        }
        match merged.len() {
            0 => Hir::new(HirKind::Empty),
            1 => merged.pop().expect("one piece"),
            _ => Hir::new(HirKind::Concat(merged)),
        }
    }

    fn alternation(alternatives: Vec<Hir>) -> Self {
        let single_characters = alternatives.iter().all(|alternative| {
            matches!(&alternative.kind, HirKind::Literal(l)
                if std::str::from_utf8(&l.0).is_ok_and(|s| s.chars().count() == 1))
        });
        let mut alternatives = alternatives;
        match alternatives.len() {
            1 => alternatives.pop().expect("one alternative"),
            // An alternative of characters is a class of them, and literals that share their start are a common
            // prefix followed by an alternative: neither is a form the rule rewrites.
            _ if single_characters || shares_a_prefix(&alternatives) => Hir::new(HirKind::Other),
            _ => Hir::new(HirKind::Alternation(alternatives)),
        }
    }
}

fn shares_a_prefix(alternatives: &[Hir]) -> bool {
    let firsts: Vec<Option<char>> = alternatives
        .iter()
        .map(|alternative| match &alternative.kind {
            HirKind::Literal(l) => std::str::from_utf8(&l.0).ok().and_then(|s| s.chars().next()),
            _ => None,
        })
        .collect();
    firsts.iter().all(Option::is_some) && firsts.windows(2).all(|pair| pair[0] == pair[1])
}

/// Reads a pattern, or says why it is not well formed.
pub(crate) fn parse(pattern: &str) -> Result<Hir, String> {
    let mut reader = Reader { chars: pattern.chars().collect(), at: 0, depth: 0 };
    let read = reader.alternation().and_then(|hir| match reader.peek() {
        None => Ok(hir),
        Some(c) => Err(format!("unopened group: unexpected '{c}' at {}", reader.at)),
    });
    read.map_err(|why| format!("regex parse error: {why}"))
}

/// What a pattern takes once compiled, estimated: a program's worth of instructions for each character, times
/// each counted repetition, which copies what it repeats.
pub(crate) fn estimated_size(pattern: &str, bytes_per_character: usize) -> usize {
    let mut size = pattern.len().saturating_mul(bytes_per_character);
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let count = after[..close]
            .rsplit(',')
            .find(|n| !n.is_empty())
            .and_then(|n| n.parse::<usize>().ok());
        if let Some(count) = count {
            size = size.saturating_mul(count.max(1));
        }
        rest = &after[close + 1..];
    }
    size
}

/// The deepest groups a pattern may nest, as the patterns' own engines refuse deeper ones: each group is a few frames
/// of the reader's recursion, and a pattern of the client's with thousands of `(` would otherwise run the engine
/// thread out of stack.
const MAX_GROUP_DEPTH: usize = 250;

struct Reader {
    chars: Vec<char>,
    at: usize,
    /// The groups open where the reader is.
    depth: usize,
}

impl Reader {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        self.at += usize::from(c.is_some());
        c
    }

    fn alternation(&mut self) -> Result<Hir, String> {
        let mut alternatives = vec![self.concat()?];
        while self.peek() == Some('|') {
            self.at += 1;
            alternatives.push(self.concat()?);
        }
        Ok(Hir::alternation(alternatives))
    }

    fn concat(&mut self) -> Result<Hir, String> {
        let mut pieces = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            pieces.push(self.repetition(atom)?);
        }
        Ok(Hir::concat(pieces))
    }

    fn repetition(&mut self, atom: Hir) -> Result<Hir, String> {
        match self.peek() {
            Some('*' | '+' | '?') => {
                self.at += 1;
                if self.peek() == Some('?') {
                    self.at += 1;
                }
                Ok(Hir::new(HirKind::Other))
            }
            Some('{') if self.counted_repetition() => Ok(Hir::new(HirKind::Other)),
            Some('{') => Err("repetition quantifier expects a valid decimal".to_owned()),
            _ => Ok(atom),
        }
    }

    /// Reads `{n}`, `{n,}` or `{n,m}` when it is there; a brace that starts none of them is an error.
    fn counted_repetition(&mut self) -> bool {
        let rest: String = self.chars[self.at..].iter().take_while(|c| **c != '}').collect();
        let closed = self.chars.get(self.at + rest.len()) == Some(&'}');
        let body = &rest[1.min(rest.len())..];
        let mut bounds = body.splitn(2, ',');
        let low = bounds.next().unwrap_or("");
        let high = bounds.next();
        let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
        let is_count = closed && digits(low) && high.is_none_or(|h| h.is_empty() || digits(h));
        if is_count {
            self.at += rest.len() + 1;
            if self.peek() == Some('?') {
                self.at += 1;
            }
        }
        is_count
    }

    fn atom(&mut self) -> Result<Hir, String> {
        let at = self.at;
        match self.next().expect("an atom starts at a character") {
            '^' => Ok(Hir::new(HirKind::Look(Look::Start))),
            '$' => Ok(Hir::new(HirKind::Look(Look::End))),
            '.' => Ok(Hir::new(HirKind::Other)),
            '*' | '+' | '?' | '{' => Err(format!("repetition operator missing expression at {at}")),
            '[' => self.class(),
            '(' => self.group(),
            '\\' => self.escape(),
            c => Ok(literal(c)),
        }
    }

    fn group(&mut self) -> Result<Hir, String> {
        if self.depth >= MAX_GROUP_DEPTH {
            return Err(format!("groups nested deeper than {MAX_GROUP_DEPTH} at {}", self.at));
        }
        self.depth += 1;
        let read = self.group_body();
        self.depth -= 1;
        read
    }

    fn group_body(&mut self) -> Result<Hir, String> {
        let capturing = if self.peek() == Some('?') {
            self.at += 1;
            match self.next() {
                Some(':') => false,
                Some('P' | '<') => {
                    while self.next().is_some_and(|c| c != '>') {}
                    true
                }
                // Flags change how what follows matches: the rule does not rewrite such a pattern.
                Some(_) => {
                    let inner = self.alternation()?;
                    self.close_group()?;
                    let _ = inner;
                    return Ok(Hir::new(HirKind::Other));
                }
                None => return Err("unclosed group".to_owned()),
            }
        } else {
            true
        };
        let sub = self.alternation()?;
        self.close_group()?;
        Ok(if capturing { Hir::new(HirKind::Capture(Capture { sub: Box::new(sub) })) } else { sub })
    }

    fn close_group(&mut self) -> Result<(), String> {
        match self.next() {
            Some(')') => Ok(()),
            _ => Err("unclosed group".to_owned()),
        }
    }

    fn class(&mut self) -> Result<Hir, String> {
        if self.peek() == Some('^') {
            self.at += 1;
        }
        // A `]` first in a class is one of its characters.
        if self.peek() == Some(']') {
            self.at += 1;
        }
        loop {
            match self.next() {
                Some(']') => return Ok(Hir::new(HirKind::Other)),
                Some('\\') => {
                    self.next().ok_or_else(|| "incomplete escape".to_owned())?;
                }
                Some('[') if self.peek() == Some(':') => {
                    while self.next().is_some_and(|c| c != ']') {}
                }
                Some(_) => {}
                None => return Err("unclosed character class".to_owned()),
            }
        }
    }

    fn escape(&mut self) -> Result<Hir, String> {
        let c = self.next().ok_or_else(|| "incomplete escape sequence".to_owned())?;
        match c {
            // A character that has a meaning in a pattern, written as itself.
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
            | '#' | '&' | '-' | '~' | ' ' => Ok(literal(c)),
            'n' => Ok(literal('\n')),
            't' => Ok(literal('\t')),
            'r' => Ok(literal('\r')),
            'f' => Ok(literal('\u{c}')),
            'v' => Ok(literal('\u{b}')),
            'a' => Ok(literal('\u{7}')),
            // Classes, anchors other than `^` and `$`, and the codes of characters: shapes the rule leaves.
            'd'
            | 'D'
            | 'w'
            | 'W'
            | 's'
            | 'S'
            | 'b'
            | 'B'
            | 'A'
            | 'z'
            | 'p'
            | 'P'
            | 'x'
            | 'u'
            | 'U'
            | '0'..='7' => {
                if matches!(c, 'p' | 'P' | 'x' | 'u' | 'U') && self.peek() == Some('{') {
                    while self.next().is_some_and(|c| c != '}') {}
                }
                Ok(Hir::new(HirKind::Other))
            }
            other => Err(format!("unrecognized escape sequence \\{other}")),
        }
    }
}

fn literal(c: char) -> Hir {
    let mut bytes = [0; 4];
    Hir::new(HirKind::Literal(Literal(c.encode_utf8(&mut bytes).as_bytes().into())))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn patterns_of_every_shape_are_read_or_refused_with_their_reason() {
        for pattern in [
            "a*?",
            "a{2}?",
            "a{2,}",
            "a{2,3}",
            "(?P<name>a)",
            "(?<n>a)",
            "(?i)a",
            "(?:a|b)",
            "[]a]",
            "[^]a]",
            "[\\]]",
            "[[:alpha:]]",
            r"\p{L}",
            r"\x41",
            r"\d+",
            r"\.",
            r"\n",
        ] {
            assert!(parse(pattern).is_ok(), "{pattern} is a pattern");
        }
        for (pattern, reason) in [
            ("a{,3}", "valid decimal"),
            ("a{2,x}", "valid decimal"),
            ("a{2", "valid decimal"),
            ("(?", "unclosed group"),
            ("(?i", "unclosed group"),
            ("(a", "unclosed group"),
            ("a)", "unopened group"),
            ("[a", "unclosed character class"),
            ("[\\", "incomplete escape"),
            ("\\", "incomplete escape sequence"),
            (r"\q", "unrecognized escape sequence"),
            ("*a", "repetition operator missing expression"),
        ] {
            let error = parse(pattern).expect_err(pattern);
            assert!(error.contains(reason), "{pattern}: {error}");
        }
    }

    #[test]
    fn a_counted_repetition_multiplies_the_estimated_size_only_when_it_is_a_count() {
        assert_eq!(estimated_size("ab", 2), 4);
        assert_eq!(estimated_size("a{3}", 2), 24);
        assert_eq!(estimated_size("a{2,5}", 1), 30);
        assert_eq!(estimated_size("a{x}", 2), 8);
        assert_eq!(estimated_size("a{3", 2), 6);
    }

    fn lit(s: &str) -> Hir {
        Hir::new(HirKind::Literal(Literal(s.as_bytes().into())))
    }

    fn look(l: Look) -> Hir {
        Hir::new(HirKind::Look(l))
    }

    #[test]
    fn literals_next_to_each_other_are_one_literal() {
        assert_eq!(parse("foo").unwrap(), lit("foo"));
        assert_eq!(parse(r"a\.b").unwrap(), lit("a.b"));
        assert_eq!(parse("").unwrap(), Hir::new(HirKind::Empty));
        assert_eq!(
            parse("^foo$").unwrap(),
            Hir::new(HirKind::Concat(vec![look(Look::Start), lit("foo"), look(Look::End)]))
        );
    }

    #[test]
    fn alternatives_groups_and_other_pieces_keep_their_shape() {
        assert_eq!(
            parse("foo|bar").unwrap(),
            Hir::new(HirKind::Alternation(vec![lit("foo"), lit("bar")]))
        );
        assert_eq!(parse("a|b").unwrap(), Hir::new(HirKind::Other), "a class");
        assert_eq!(parse("foo|fob").unwrap(), Hir::new(HirKind::Other), "a common prefix");
        let group = parse("^(foo|bar)$").unwrap();
        let HirKind::Concat(pieces) = group.kind() else { panic!("{group:?}") };
        assert!(matches!(pieces[1].kind(), HirKind::Capture(_)));
        assert_eq!(parse("(?:foo)").unwrap(), lit("foo"));
        for other in ["a*", ".", "[ab]", r"\d", "(?i)a", "x{2,3}"] {
            let hir = parse(other).unwrap();
            assert!(
                hir.kind() == &HirKind::Other || matches!(hir.kind(), HirKind::Concat(_)),
                "{other}"
            );
        }
        assert!(parse("a{").is_err(), "a brace that starts no count");
    }

    #[test]
    fn a_counted_repetition_multiplies_what_a_pattern_takes() {
        assert_eq!(estimated_size("abc", 32), 96);
        assert_eq!(estimated_size("a{5}", 32), 4 * 32 * 5);
        assert_eq!(estimated_size("a{2,7}b{3,}", 1), 11 * 7 * 3);
        assert!(estimated_size("a{5}{5}{5}{5}{5}{5}", 32) > 256 * 1024);
    }

    #[test]
    fn a_pattern_that_is_not_well_formed_is_refused() {
        for bad in ["(", "(a", "a)", "[a", "*a", r"\", r"\q"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn groups_nested_past_the_limit_are_refused_without_running_out_of_stack() {
        let nested = |n: usize| format!("{}a{}", "(".repeat(n), ")".repeat(n));
        assert!(parse(&nested(MAX_GROUP_DEPTH)).is_ok());
        let deeper = parse(&nested(MAX_GROUP_DEPTH + 1)).unwrap_err();
        assert!(deeper.contains("nested deeper"), "{deeper}");
        // A client's pattern of a million groups is refused as soon as it passes the limit.
        assert!(parse(&"(".repeat(1_000_000)).is_err());
        assert!(parse(&"(?:".repeat(1_000_000)).is_err());
        // Groups one after another are not nested: any number of them reads.
        assert!(parse(&"(a)".repeat(10_000)).is_ok());
    }
}
