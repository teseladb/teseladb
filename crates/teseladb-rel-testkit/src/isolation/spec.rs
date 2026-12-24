//! Translated from src/test/isolation/specparse.y and src/test/isolation/specscanner.l of the reference (see NOTICE).

/// A file of a case: what several sessions do and in which orders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spec {
    /// What is run before each order, one after another.
    pub setups: Vec<String>,
    /// What is run after each order.
    pub teardown: Option<String>,
    /// The sessions.
    pub sessions: Vec<Actor>,
    /// The orders of the file; without any, every one there can be.
    pub permutations: Vec<Vec<Planned>>,
}

/// A session of a case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Actor {
    /// Its name.
    pub name: String,
    /// What it runs before each order.
    pub setup: Option<String>,
    /// What it runs after each order.
    pub teardown: Option<String>,
    /// Its steps, in their order.
    pub steps: Vec<Step>,
}

/// A step: some statements with a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Its name, which no other step has.
    pub name: String,
    /// Its text.
    pub sql: String,
}

/// Where a step is: its session and its place in it.
pub type Place = (usize, usize);

/// A step in an order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    /// The step.
    pub step: Place,
    /// What has to happen before the step is told as done.
    pub blockers: Vec<Blocker>,
}

/// What a step waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// It is told as waiting once, whatever happens.
    Once,
    /// Another step has to be done.
    Step(Place),
    /// The session of another step has to get this many notices.
    Notices(Place, usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Quoted(String),
    Sql(String),
    Number(usize),
    Mark(char),
}

fn tokens(text: &str) -> Result<Vec<(Token, usize)>, String> {
    let (mut out, mut at) = (Vec::new(), 0);
    let name = |c: char| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii();
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let line = text[..at].matches('\n').count() + 1;
        let length = |more: &dyn Fn(char) -> bool| rest.find(|c| !more(c)).unwrap_or(rest.len());
        let (token, len) = match c {
            '#' => (None, rest.find('\n').unwrap_or(rest.len())),
            c if c.is_ascii_whitespace() => (None, 1),
            '{' => {
                let end = rest.find('}').ok_or(format!("unterminated sql block at line {line}"))?;
                // The ends of line at the ends stay.
                let blank = |c: char| matches!(c, ' ' | '\t' | '\r' | '\x0c');
                let sql = rest[1..end].trim_matches(blank);
                (Some(Token::Sql(sql.to_owned())), end + 1)
            }
            '"' => {
                let (mut name, mut end) = (String::new(), 1);
                loop {
                    let more = rest[end..].find('"');
                    let more =
                        more.ok_or(format!("unterminated quoted identifier at line {line}"))?;
                    name += &rest[end..end + more];
                    end += more + 1;
                    if !rest[end..].starts_with('"') {
                        break;
                    }
                    name.push('"');
                    end += 1;
                }
                (Some(Token::Quoted(name)), end)
            }
            '0'..='9' => {
                let len = length(&|c| c.is_ascii_digit());
                let number = rest[..len].parse().map_err(|e| format!("{e} at line {line}"))?;
                (Some(Token::Number(number)), len)
            }
            '(' | ')' | ',' | '*' => (Some(Token::Mark(c)), 1),
            c if name(c) => {
                let len = length(&|c| name(c) || c.is_ascii_digit() || c == '$');
                (Some(Token::Word(rest[..len].to_owned())), len)
            }
            c => {
                let what = format!("unexpected character \"{c}\"");
                return Err(format!("syntax error at line {line}: {what}"));
            }
        };
        out.extend(token.map(|t| (t, line)));
        at += len;
    }
    Ok(out)
}

const KEYWORDS: [&str; 6] = ["notices", "permutation", "session", "setup", "step", "teardown"];

struct Parser {
    tokens: Vec<(Token, usize)>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at).map(|(t, _)| t)
    }

    fn take(&mut self) -> Option<Token> {
        self.at += 1;
        self.tokens.get(self.at - 1).map(|(t, _)| t.clone())
    }

    fn wrong<T>(&self, wanted: &str) -> Result<T, String> {
        let line = self.tokens.get(self.at).or(self.tokens.last()).map_or(1, |(_, line)| *line);
        Err(format!("syntax error at line {line}: {wanted} was expected"))
    }

    fn keyword(&mut self, word: &str) -> bool {
        let is = matches!(self.peek(), Some(Token::Word(w)) if w == word);
        self.at += usize::from(is);
        is
    }

    fn mark(&mut self, mark: char) -> bool {
        let is = self.peek() == Some(&Token::Mark(mark));
        self.at += usize::from(is);
        is
    }

    fn name_if_any(&mut self) -> Option<String> {
        match self.peek()? {
            Token::Word(w) if KEYWORDS.contains(&w.as_str()) => None,
            Token::Word(w) | Token::Quoted(w) => {
                let name = w.clone();
                self.at += 1;
                Some(name)
            }
            _ => None,
        }
    }

    fn name(&mut self) -> Result<String, String> {
        self.name_if_any().map_or_else(|| self.wrong("a name"), Ok)
    }

    fn sql(&mut self) -> Result<String, String> {
        match self.take() {
            Some(Token::Sql(sql)) => Ok(sql),
            _ => {
                self.at -= 1;
                self.wrong("a block of statements")
            }
        }
    }

    fn block(&mut self, word: &str) -> Result<Option<String>, String> {
        if self.keyword(word) { self.sql().map(Some) } else { Ok(None) }
    }

    fn actor(&mut self) -> Result<Actor, String> {
        let (name, setup) = (self.name()?, self.block("setup")?);
        let mut steps = Vec::new();
        while self.keyword("step") {
            steps.push(Step { name: self.name()?, sql: self.sql()? });
        }
        if steps.is_empty() {
            return self.wrong("a step");
        }
        Ok(Actor { name, setup, steps, teardown: self.block("teardown")? })
    }

    /// The names of an order, each with what it waits for.
    fn order(&mut self) -> Result<Vec<Named>, String> {
        let mut out = Vec::new();
        while let Some(name) = self.name_if_any() {
            let mut blockers = Vec::new();
            if self.mark('(') {
                loop {
                    blockers.push(if self.mark('*') {
                        NamedBlocker::Once
                    } else {
                        let step = self.name()?;
                        match self.keyword("notices") {
                            false => NamedBlocker::Step(step),
                            true => match self.take() {
                                Some(Token::Number(n)) => NamedBlocker::Notices(step, n),
                                _ => return self.wrong("a number"),
                            },
                        }
                    });
                    if !self.mark(',') {
                        break;
                    }
                }
                if !self.mark(')') {
                    return self.wrong("\")\"");
                }
            }
            out.push((name, blockers));
        }
        if out.is_empty() { self.wrong("the name of a step") } else { Ok(out) }
    }
}

type Named = (String, Vec<NamedBlocker>);

enum NamedBlocker {
    Once,
    Step(String),
    Notices(String, usize),
}

impl Spec {
    /// Reads a file.
    ///
    /// # Errors
    ///
    /// What is wrong in it.
    pub fn parse(text: &str) -> Result<Spec, String> {
        let mut p = Parser { tokens: tokens(text)?, at: 0 };
        let mut spec = Spec::default();
        while let Some(sql) = p.block("setup")? {
            spec.setups.push(sql);
        }
        spec.teardown = p.block("teardown")?;
        while p.keyword("session") {
            let actor = p.actor()?;
            spec.sessions.push(actor);
        }
        if spec.sessions.is_empty() {
            return p.wrong("a session");
        }
        spec.check_names()?;
        while p.keyword("permutation") {
            let order = p.order()?;
            let planned = order.iter().map(|named| spec.planned(&order, named));
            let planned = planned.collect::<Result<_, String>>()?;
            spec.permutations.push(planned);
        }
        if p.peek().is_some() { p.wrong("the end of the file") } else { Ok(spec) }
    }

    fn check_names(&self) -> Result<(), String> {
        let mut names: Vec<_> = self.places().map(|(at, _)| &self.step(at).name).collect();
        names.sort_unstable();
        match names.windows(2).find(|w| w[0] == w[1]) {
            Some(twice) => Err(format!("duplicate step name: {}", twice[0])),
            None => Ok(()),
        }
    }

    fn places(&self) -> impl Iterator<Item = (Place, &Step)> {
        let of = |(i, a): (usize, &'_ Actor)| (0..a.steps.len()).map(move |j| (i, j));
        self.sessions.iter().enumerate().flat_map(of).map(|at| (at, self.step(at)))
    }

    /// The step at a place.
    pub fn step(&self, (session, step): Place) -> &Step {
        &self.sessions[session].steps[step]
    }

    fn find(&self, name: &str) -> Option<Place> {
        self.places().find(|(_, step)| step.name == name).map(|(at, _)| at)
    }

    fn planned(&self, order: &[Named], (name, blockers): &Named) -> Result<Planned, String> {
        let undefined = || format!("undefined step \"{name}\" specified in permutation");
        let step = self.find(name).ok_or_else(undefined)?;
        let other = |blocker: &str| {
            let there = order.iter().any(|(n, _)| n == blocker);
            let Some(at) = self.find(blocker).filter(|_| there) else {
                return Err(format!(
                    "undefined blocking step \"{blocker}\" referenced in permutation step \"{name}\""
                ));
            };
            if at.0 == step.0 {
                return Err(format!("permutation step \"{name}\" cannot block on its own session"));
            }
            Ok(at)
        };
        let blockers = blockers.iter().map(|b| match b {
            NamedBlocker::Once => Ok(Blocker::Once),
            NamedBlocker::Step(name) => other(name).map(Blocker::Step),
            NamedBlocker::Notices(name, n) => other(name).map(|at| Blocker::Notices(at, *n)),
        });
        Ok(Planned { step, blockers: blockers.collect::<Result<_, String>>()? })
    }

    /// The steps no order of the file has, by their names.
    pub fn unused(&self) -> Vec<&str> {
        let used = |at: Place| self.permutations.iter().flatten().any(|p| p.step == at);
        let left = self.places().filter(|(at, _)| !self.permutations.is_empty() && !used(*at));
        let mut names: Vec<_> = left.map(|(_, step)| step.name.as_str()).collect();
        names.sort_unstable();
        names
    }

    /// The orders to run: those of the file, or every one there can be.
    pub fn orders(&self) -> Vec<Vec<Planned>> {
        if !self.permutations.is_empty() {
            return self.permutations.clone();
        }
        let mut out = Vec::new();
        self.mix(&mut vec![0; self.sessions.len()], &mut Vec::new(), &mut out);
        out
    }

    fn mix(&self, taken: &mut [usize], order: &mut Vec<Planned>, out: &mut Vec<Vec<Planned>>) {
        let mut found = false;
        for i in 0..self.sessions.len() {
            if taken[i] < self.sessions[i].steps.len() {
                found = true;
                order.push(Planned { step: (i, taken[i]), blockers: Vec::new() });
                taken[i] += 1;
                self.mix(taken, order, out);
                taken[i] -= 1;
                order.pop();
            }
        }
        if !found {
            out.push(order.clone());
        }
    }
}
