//! The grammar files: declarations, rules and the code of their actions.
//!
//! ```text
//! %value Str Option<String>           a kind of semantic value and its type
//! %token <Str> IDENT SCONST           terminals, with a kind or without one
//! %keyword <Kw> abort ABORT_P unreserved bare
//! %type <List> name_list              the kind of some nonterminals
//! %left '+' '-'                       precedence, from the lowest; also %right and %nonassoc
//! %start name_list
//! name_list
//!     : name { vec![$1] }
//!     | name_list ',' name { append($1, $3) }
//!     ;
//! ```
//!
//! A rule can end with `%prec TOKEN` before its action, and with `%flat` when it does not make its tree deeper. In the
//! code, `$n` is the value of the symbol `n`, `@n` its location and `@$` that of the rule.

use std::collections::HashMap;

/// How a token associates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assoc {
    /// Groups from the left.
    Left,
    /// Groups from the right.
    Right,
    /// Does not group.
    None,
}

/// A terminal or a nonterminal.
#[derive(Clone, Debug)]
pub struct Symbol {
    /// Its name; a character between quotes for those written so.
    pub name: String,
    /// The kind of its value.
    pub kind: Option<String>,
    /// The level of its precedence, from 1, and how it associates.
    pub prec: Option<(u32, Assoc)>,
}

/// A word of the language.
#[derive(Clone, Debug)]
pub struct Keyword {
    /// The word.
    pub text: String,
    /// Its terminal.
    pub token: usize,
    /// How reserved it is.
    pub category: String,
    /// Whether it can be a label without `AS`.
    pub bare: bool,
}

/// One way to make a nonterminal.
#[derive(Clone, Debug)]
pub struct Rule {
    /// The nonterminal, as a symbol.
    pub lhs: usize,
    /// The symbols it is made of.
    pub rhs: Vec<usize>,
    /// Its precedence.
    pub prec: Option<(u32, Assoc)>,
    /// The code that makes its value.
    pub action: Option<String>,
    /// Whether it does not make the tree deeper.
    pub flat: bool,
    /// The file it is in.
    pub file: usize,
    /// The line of its first symbol.
    pub line: usize,
}

/// A grammar. The terminals come first, 0 is the end of the input, and rule 0 accepts.
#[derive(Clone, Debug, Default)]
pub struct Grammar {
    /// Every symbol.
    pub symbols: Vec<Symbol>,
    /// How many are terminals.
    pub terminals: usize,
    /// Every rule.
    pub rules: Vec<Rule>,
    /// The kinds of values and their types, in order.
    pub values: Vec<(String, String)>,
    /// The words.
    pub keywords: Vec<Keyword>,
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Name(String),
    Char(String),
    Directive(String),
    Kind(String),
    Code(String),
    Mark(char),
}

struct Scanner<'a> {
    file: &'a str,
    text: &'a str,
    offset: usize,
}

impl<'a> Scanner<'a> {
    fn line(&self) -> usize {
        self.text[..self.offset].matches('\n').count() + 1
    }

    fn fail<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{}:{}: {what}", self.file, self.line()))
    }

    fn rest(&self) -> &'a str {
        &self.text[self.offset..]
    }

    fn skip(&mut self) {
        loop {
            let rest = self.rest();
            let blank = rest.len() - rest.trim_start().len();
            self.offset += blank;
            let rest = self.rest();
            if !rest.starts_with("//") {
                return;
            }
            self.offset += rest.find('\n').unwrap_or(rest.len());
        }
    }

    fn word(&mut self) -> &'a str {
        let rest = self.rest();
        let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len());
        self.offset += end;
        &rest[..end]
    }

    /// The rest of the line.
    fn line_rest(&mut self) -> &'a str {
        let rest = self.rest();
        let end = rest.find('\n').unwrap_or(rest.len());
        self.offset += end;
        rest[..end].trim()
    }

    fn next(&mut self) -> Result<Option<Token>, String> {
        self.skip();
        let Some(c) = self.rest().chars().next() else { return Ok(None) };
        Ok(Some(match c {
            '%' => {
                self.offset += 1;
                Token::Directive(self.word().to_owned())
            }
            '<' => {
                self.offset += 1;
                let kind = self.word().to_owned();
                if !self.rest().starts_with('>') {
                    return self.fail("a kind ends with >");
                }
                self.offset += 1;
                Token::Kind(kind)
            }
            '\'' => {
                let Some(text) = self.rest().get(..3).filter(|t| t.ends_with('\'')) else {
                    return self.fail("a character is written between quotes");
                };
                self.offset += 3;
                Token::Char(text.to_owned())
            }
            '{' => Token::Code(self.code()?),
            ':' | '|' | ';' => {
                self.offset += 1;
                Token::Mark(c)
            }
            c if c.is_ascii_alphabetic() || c == '_' => Token::Name(self.word().to_owned()),
            c => return self.fail(&format!("unexpected {c:?}")),
        }))
    }

    /// The code between two braces, without them.
    fn code(&mut self) -> Result<String, String> {
        let text = self.rest();
        let bytes = text.as_bytes();
        let (mut depth, mut i) = (0usize, 0usize);
        while i < bytes.len() {
            match bytes[i] {
                b'{' => depth += 1,
                b'}' if depth == 1 => {
                    self.offset += i + 1;
                    return Ok(text[1..i].trim().to_owned());
                }
                b'}' => depth -= 1,
                b'"' => {
                    i += 1;
                    while i < bytes.len() && bytes[i] != b'"' {
                        i += 1 + usize::from(bytes[i] == b'\\');
                    }
                }
                b'\'' if bytes.get(i + 2) == Some(&b'\'') => i += 2,
                _ => {}
            }
            i += 1;
        }
        self.fail("the code has no end")
    }
}

/// What is read before the symbols have their numbers.
#[derive(Default)]
struct Draft {
    tokens: Vec<Symbol>,
    types: HashMap<String, String>,
    rules: Vec<DraftRule>,
    keywords: Vec<(String, String, String, bool)>,
    values: Vec<(String, String)>,
    start: Option<String>,
    level: u32,
}

struct DraftRule {
    lhs: String,
    rhs: Vec<String>,
    prec: Option<String>,
    action: Option<String>,
    flat: bool,
    file: usize,
    line: usize,
}

impl Draft {
    fn token(&mut self, name: &str) -> &mut Symbol {
        let place = self.tokens.iter().position(|t| t.name == name).unwrap_or_else(|| {
            self.tokens.push(Symbol { name: name.to_owned(), kind: None, prec: None });
            self.tokens.len() - 1
        });
        &mut self.tokens[place]
    }

    fn directive(&mut self, s: &mut Scanner<'_>, name: &str) -> Result<(), String> {
        match name {
            "value" => {
                s.skip();
                let kind = s.word().to_owned();
                self.values.push((kind, s.line_rest().to_owned()));
            }
            "start" => {
                s.skip();
                self.start = Some(s.word().to_owned());
            }
            "keyword" => {
                let line = s.line_rest();
                let parts: Vec<&str> = line.split_whitespace().collect();
                let [kind, text, token, category, label] = parts[..] else {
                    return s.fail("%keyword <Kind> word TOKEN category bare|as");
                };
                let kind = kind.trim_matches(['<', '>']).to_owned();
                self.token(token).kind = Some(kind);
                self.keywords.push((
                    text.to_owned(),
                    token.to_owned(),
                    category.to_owned(),
                    label == "bare",
                ));
            }
            "token" | "type" | "left" | "right" | "nonassoc" => {
                let mut kind = None;
                self.level += u32::from(!matches!(name, "token" | "type"));
                loop {
                    let start = s.offset;
                    match s.next()? {
                        Some(Token::Kind(k)) => kind = Some(k),
                        Some(Token::Name(n) | Token::Char(n)) => {
                            // The name of the next rule ends the list.
                            let after = s.offset;
                            if s.next()? == Some(Token::Mark(':')) {
                                s.offset = start;
                                return Ok(());
                            }
                            s.offset = after;
                            self.declare(name, &n, kind.as_deref());
                        }
                        _ => {
                            s.offset = start;
                            return Ok(());
                        }
                    }
                }
            }
            other => return s.fail(&format!("unknown directive %{other}")),
        }
        Ok(())
    }

    fn declare(&mut self, directive: &str, name: &str, kind: Option<&str>) {
        let assoc = match directive {
            "type" => {
                self.types.insert(name.to_owned(), kind.unwrap_or_default().to_owned());
                return;
            }
            "token" => {
                self.token(name).kind = kind.map(str::to_owned);
                return;
            }
            "left" => Assoc::Left,
            "right" => Assoc::Right,
            _ => Assoc::None,
        };
        let level = self.level;
        self.token(name).prec = Some((level, assoc));
    }

    fn rule(&mut self, s: &mut Scanner<'_>, lhs: &str, file: usize) -> Result<(), String> {
        if s.next()? != Some(Token::Mark(':')) {
            return s.fail("a rule is its name, a colon and its symbols");
        }
        loop {
            s.skip();
            let mut rule = DraftRule {
                lhs: lhs.to_owned(),
                rhs: Vec::new(),
                prec: None,
                action: None,
                flat: false,
                file,
                line: s.line(),
            };
            let end = loop {
                match s.next()? {
                    Some(Token::Mark(c @ ('|' | ';'))) => break c,
                    Some(_) if rule.action.is_some() => {
                        return s.fail("the code goes at the end of a rule");
                    }
                    Some(Token::Name(n) | Token::Char(n)) => rule.rhs.push(n),
                    Some(Token::Code(c)) => rule.action = Some(c),
                    Some(Token::Directive(d)) if d == "flat" => rule.flat = true,
                    Some(Token::Directive(d)) if d == "empty" => {}
                    Some(Token::Directive(d)) if d == "prec" => match s.next()? {
                        Some(Token::Name(n) | Token::Char(n)) => rule.prec = Some(n),
                        _ => return s.fail("%prec needs a token"),
                    },
                    _ => return s.fail("a rule ends with ; or with |"),
                }
            };
            self.rules.push(rule);
            if end == ';' {
                return Ok(());
            }
        }
    }

    fn finish(self, files: &[(String, String)]) -> Result<Grammar, String> {
        let mut symbols = vec![Symbol { name: "$end".to_owned(), kind: None, prec: None }];
        symbols.extend(self.tokens);
        let terminals = symbols.len();
        symbols.push(Symbol { name: "$accept".to_owned(), kind: None, prec: None });
        let mut numbers: HashMap<String, usize> =
            symbols.iter().enumerate().map(|(i, s)| (s.name.clone(), i)).collect();
        for rule in &self.rules {
            if numbers.get(&rule.lhs).is_some_and(|n| *n < terminals) {
                return Err(format!("{} is a token and has rules", rule.lhs));
            }
            numbers.entry(rule.lhs.clone()).or_insert_with(|| {
                let kind = self.types.get(&rule.lhs).cloned();
                symbols.push(Symbol { name: rule.lhs.clone(), kind, prec: None });
                symbols.len() - 1
            });
        }
        if let Some(name) = self.types.keys().find(|n| !numbers.contains_key(*n)) {
            return Err(format!("{name} has a type and no rules"));
        }
        let start = self.start.or_else(|| self.rules.first().map(|r| r.lhs.clone()));
        let start = start.and_then(|s| numbers.get(&s).copied()).ok_or("the grammar is empty")?;
        let mut rules = vec![Rule {
            lhs: terminals,
            rhs: vec![start, 0],
            prec: None,
            action: None,
            flat: true,
            file: 0,
            line: 0,
        }];
        for draft in self.rules {
            let place = format!("{}:{}", files[draft.file].0, draft.line);
            let rhs = draft.rhs.iter().map(|name| {
                numbers.get(name).copied().ok_or_else(|| format!("{place}: {name} is nothing"))
            });
            let rhs = rhs.collect::<Result<Vec<usize>, String>>()?;
            let prec = match &draft.prec {
                Some(name) => numbers
                    .get(name)
                    .and_then(|n| symbols[*n].prec)
                    .ok_or_else(|| format!("{place}: {name} has no precedence"))?
                    .into(),
                None => rhs.iter().rev().find(|s| **s < terminals).and_then(|s| symbols[*s].prec),
            };
            let lhs = numbers[&draft.lhs];
            let kind = &symbols[lhs].kind;
            if draft.action.is_none()
                && kind.is_some()
                && let Some(first) = rhs.first()
                && symbols[*first].kind != *kind
            {
                return Err(format!(
                    "{place}: {} is {kind:?} and its first symbol {:?}",
                    draft.lhs, symbols[*first].kind
                ));
            }
            let list = kind.as_deref() == Some("List") && rhs.first() == Some(&lhs);
            rules.push(Rule {
                lhs,
                rhs,
                prec,
                action: draft.action,
                flat: draft.flat || list,
                file: draft.file,
                line: draft.line,
            });
        }
        let mut keywords: Vec<Keyword> = self
            .keywords
            .into_iter()
            .map(|(text, token, category, bare)| Keyword {
                text,
                token: numbers[&token],
                category,
                bare,
            })
            .collect();
        keywords.sort_by(|a, b| a.text.cmp(&b.text));
        Ok(Grammar { symbols, terminals, rules, values: self.values, keywords })
    }
}

/// Reads the files of a grammar, each one with its name.
pub fn read(files: &[(String, String)]) -> Result<Grammar, String> {
    let mut draft = Draft::default();
    for (number, (file, text)) in files.iter().enumerate() {
        let mut s = Scanner { file, text, offset: 0 };
        while let Some(token) = s.next()? {
            match token {
                Token::Directive(name) => draft.directive(&mut s, &name)?,
                Token::Name(name) => draft.rule(&mut s, &name, number)?,
                other => return s.fail(&format!("unexpected {other:?}")),
            }
        }
    }
    draft.finish(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Result<Grammar, String> {
        read(&[("g".to_owned(), text.to_owned())])
    }

    #[test]
    fn the_declarations_and_the_rules_are_read() {
        let g = one("%value N i32\n%token <N> NUM // a number\n%token '-'\n%left '+'\n%right NEG\n%type <N> e\n\
                     e : NUM | e '+' e { $1 + \"}\".len() + '}' } | '-' e %prec NEG %flat { -$2 } ;")
        .unwrap();
        assert_eq!((g.terminals, g.rules.len()), (5, 4));
        assert_eq!(g.rules[2].prec, Some((1, Assoc::Left)));
        assert_eq!(g.rules[2].action.as_deref(), Some("$1 + \"}\".len() + '}'"));
        assert_eq!((g.rules[3].prec, g.rules[3].flat), (Some((2, Assoc::Right)), true));
        assert_eq!(g.values, [("N".to_owned(), "i32".to_owned())]);
    }

    #[test]
    fn a_wrong_grammar_says_where() {
        assert_eq!(one("e : x ;").unwrap_err(), "g:1: x is nothing");
        assert!(one("%token A\ne : A { x ").unwrap_err().starts_with("g:2: "));
        assert!(
            one("%token <S> A\n%type <N> e\ne : A ;").unwrap_err().contains("its first symbol")
        );
        assert!(one("%token A\nA : A ;").unwrap_err().contains("is a token"));
    }

    #[test]
    fn the_words_come_in_order() {
        let g = one("%keyword <K> then THEN reserved as\n%keyword <K> all ALL_P unreserved bare\ne : THEN ;")
            .unwrap();
        let words: Vec<_> = g.keywords.iter().map(|k| (k.text.as_str(), k.bare)).collect();
        assert_eq!(words, [("all", true), ("then", false)]);
    }
}
