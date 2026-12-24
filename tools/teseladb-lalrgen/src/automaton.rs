//! The states of the parser and the tokens each reduction looks ahead to, with the method of DeRemer and Pennello.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use crate::grammar::{Assoc, Grammar};

/// What a state does with a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Goes to a state.
    Shift(usize),
    /// Makes a nonterminal with a rule. Rule 0 accepts.
    Reduce(usize),
    /// Fails, by a token that does not group.
    Error,
}

/// A state.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// What to do with each token that can come.
    pub actions: BTreeMap<usize, Action>,
    /// Where to go after making each nonterminal.
    pub gotos: BTreeMap<usize, usize>,
}

/// A set of tokens.
#[derive(Clone, Debug, PartialEq)]
struct Set(Vec<u64>);

impl Set {
    fn new(size: usize) -> Set {
        Set(vec![0; size.div_ceil(64)])
    }

    fn insert(&mut self, n: usize) {
        self.0[n / 64] |= 1 << (n % 64);
    }

    fn union(&mut self, other: &Set) {
        self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a |= b);
    }

    fn iter(&self) -> impl Iterator<Item = usize> {
        let word = |(i, w): (usize, &u64)| {
            let w = *w;
            (0..64).filter(move |b| (w >> b) & 1 == 1).map(move |b| i * 64 + b)
        };
        self.0.iter().enumerate().flat_map(word)
    }
}

/// A rule and how many of its symbols were read.
type Item = (usize, usize);

/// Where each symbol goes from each state.
type Moves = Vec<BTreeMap<usize, usize>>;

/// The rules of each nonterminal, by symbol.
fn rules_of(g: &Grammar) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new(); g.symbols.len()];
    g.rules.iter().enumerate().for_each(|(i, r)| out[r.lhs].push(i));
    out
}

/// The items of a state, those of its nonterminals too.
fn closure(g: &Grammar, by_lhs: &[Vec<usize>], kernel: &[Item]) -> Vec<Item> {
    let mut items = kernel.to_vec();
    let mut seen = vec![false; g.symbols.len()];
    let mut i = 0;
    while let Some(&(rule, dot)) = items.get(i) {
        i += 1;
        if let Some(&symbol) = g.rules[rule].rhs.get(dot)
            && symbol >= g.terminals
            && !std::mem::replace(&mut seen[symbol], true)
        {
            items.extend(by_lhs[symbol].iter().map(|r| (*r, 0)));
        }
    }
    items
}

fn moves(g: &Grammar, by_lhs: &[Vec<usize>]) -> Moves {
    let mut states: Vec<Vec<Item>> = vec![vec![(0, 0)]];
    let mut numbers = HashMap::from([(states[0].clone(), 0)]);
    let mut moves = Moves::new();
    while let Some(kernel) = states.get(moves.len()) {
        let mut next: BTreeMap<usize, Vec<Item>> = BTreeMap::new();
        for (rule, dot) in closure(g, by_lhs, kernel) {
            if let Some(&symbol) = g.rules[rule].rhs.get(dot) {
                next.entry(symbol).or_default().push((rule, dot + 1));
            }
        }
        let mut row = BTreeMap::new();
        for (symbol, mut kernel) in next {
            kernel.sort_unstable();
            let number = *numbers.entry(kernel.clone()).or_insert_with(|| {
                states.push(kernel);
                states.len() - 1
            });
            row.insert(symbol, number);
        }
        moves.push(row);
    }
    moves
}

fn nullable(g: &Grammar) -> Vec<bool> {
    let mut out = vec![false; g.symbols.len()];
    loop {
        let mut changed = false;
        for rule in &g.rules {
            if !out[rule.lhs] && rule.rhs.iter().all(|s| out[*s]) {
                out[rule.lhs] = true;
                changed = true;
            }
        }
        if !changed {
            return out;
        }
    }
}

/// Joins to the set of each node those of the nodes it reaches: the nodes of a cycle share theirs.
fn spread(sets: &mut [Set], edges: &[Vec<usize>]) {
    const DONE: usize = usize::MAX;
    let mut mark = vec![0usize; sets.len()];
    let mut stack: Vec<usize> = Vec::new();
    // The calls of the recursive method: a node, its depth and the next edge to follow.
    let mut calls: Vec<(usize, usize, usize)> = Vec::new();
    for root in 0..sets.len() {
        if mark[root] != 0 {
            continue;
        }
        stack.push(root);
        mark[root] = stack.len();
        calls.push((root, stack.len(), 0));
        while let Some((node, depth, edge)) = calls.pop() {
            if let Some(&to) = edges[node].get(edge) {
                if mark[to] == 0 {
                    calls.push((node, depth, edge));
                    stack.push(to);
                    mark[to] = stack.len();
                    calls.push((to, stack.len(), 0));
                    continue;
                }
                mark[node] = mark[node].min(mark[to]);
                let from = sets[to].clone();
                sets[node].union(&from);
                calls.push((node, depth, edge + 1));
                continue;
            }
            if mark[node] != depth {
                continue;
            }
            while let Some(top) = stack.pop() {
                mark[top] = DONE;
                if top == node {
                    break;
                }
                sets[top] = sets[node].clone();
            }
        }
    }
}

/// The tokens after each reduction, by state and rule.
fn lookaheads(g: &Grammar, moves: &Moves) -> BTreeMap<(usize, usize), Set> {
    let nullable = nullable(g);
    let mut numbers = HashMap::new();
    let mut transitions = Vec::new();
    for (state, row) in moves.iter().enumerate() {
        for (&symbol, &to) in row.range(g.terminals..) {
            numbers.insert((state, symbol), transitions.len());
            transitions.push((state, symbol, to));
        }
    }
    let mut sets = Vec::new();
    let mut reads = Vec::new();
    for (_, _, to) in &transitions {
        let mut set = Set::new(g.terminals);
        moves[*to].range(..g.terminals).for_each(|(s, _)| set.insert(*s));
        sets.push(set);
        let next = moves[*to].range(g.terminals..).filter(|(s, _)| nullable[**s]);
        reads.push(next.map(|(s, _)| numbers[&(*to, *s)]).collect());
    }
    spread(&mut sets, &reads);
    let by_lhs = rules_of(g);
    let mut includes = vec![Vec::new(); transitions.len()];
    let mut out: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    for (number, (state, symbol, _)) in transitions.iter().enumerate() {
        for &rule in &by_lhs[*symbol] {
            let rhs = &g.rules[rule].rhs;
            let mut at = *state;
            for (i, s) in rhs.iter().enumerate() {
                if *s >= g.terminals && rhs[i + 1..].iter().all(|s| nullable[*s]) {
                    includes[numbers[&(at, *s)]].push(number);
                }
                at = moves[at][s];
            }
            out.entry((at, rule)).or_default().push(number);
        }
    }
    spread(&mut sets, &includes);
    let join = |transitions: Vec<usize>| {
        let mut set = Set::new(g.terminals);
        transitions.iter().for_each(|t| set.union(&sets[*t]));
        set
    };
    out.into_iter().map(|(key, t)| (key, join(t))).collect()
}

fn rule_text(g: &Grammar, rule: usize) -> String {
    let r = &g.rules[rule];
    let rhs: Vec<&str> = r.rhs.iter().map(|s| g.symbols[*s].name.as_str()).collect();
    format!("{} : {} (line {})", g.symbols[r.lhs].name, rhs.join(" "), r.line)
}

/// Decides between reading a token and reducing by their precedences, or `None` when they say nothing.
fn resolve(g: &Grammar, token: usize, to: usize, rule: usize) -> Option<Action> {
    let (rule_level, _) = g.rules[rule].prec?;
    let (level, assoc) = g.symbols[token].prec?;
    Some(match (rule_level.cmp(&level), assoc) {
        (Ordering::Greater, _) | (Ordering::Equal, Assoc::Left) => Action::Reduce(rule),
        (Ordering::Less, _) | (Ordering::Equal, Assoc::Right) => Action::Shift(to),
        (Ordering::Equal, Assoc::None) => Action::Error,
    })
}

/// The states of the parser of a grammar. A conflict the precedences do not solve is an error.
pub fn build(g: &Grammar) -> Result<Vec<State>, String> {
    let moves = moves(g, &rules_of(g));
    let ahead = lookaheads(g, &moves);
    let mut states: Vec<State> = Vec::with_capacity(moves.len());
    for row in &moves {
        let read = |(&s, &to): (&usize, &usize)| {
            (s, if s == 0 { Action::Reduce(0) } else { Action::Shift(to) })
        };
        states.push(State {
            actions: row.range(..g.terminals).map(read).collect(),
            gotos: row.range(g.terminals..).map(|(s, to)| (*s, *to)).collect(),
        });
    }
    let mut conflicts = Vec::new();
    for ((state, rule), tokens) in ahead {
        for token in tokens.iter() {
            let old = states[state].actions.get(&token).copied();
            let new = match old {
                None => Some(Action::Reduce(rule)),
                Some(Action::Shift(to)) => resolve(g, token, to, rule),
                Some(Action::Error) => Some(Action::Error),
                Some(Action::Reduce(_)) => None,
            };
            if let Some(action) = new {
                states[state].actions.insert(token, action);
                continue;
            }
            let other = match old {
                Some(Action::Reduce(other)) => rule_text(g, other),
                _ => "the token can be read".to_owned(),
            };
            let name = &g.symbols[token].name;
            let text = format!("before {name}:\n  {}\n  {other}", rule_text(g, rule));
            if !conflicts.contains(&text) {
                conflicts.push(text);
            }
        }
    }
    if conflicts.is_empty() {
        return Ok(states);
    }
    Err(format!("{} conflicts\n{}", conflicts.len(), conflicts.join("\n")))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::grammar::read;

    /// The grammar of a text.
    pub fn grammar(text: &str) -> Grammar {
        read(&[("g".to_owned(), text.to_owned())]).unwrap()
    }

    /// Runs the states over some tokens and gives the rules it reduced.
    fn run(g: &Grammar, states: &[State], input: &str) -> Option<Vec<usize>> {
        let token = |name: &str| g.symbols.iter().position(|s| s.name.trim_matches('\'') == name);
        let mut input = input.split_whitespace().map(|t| token(t).unwrap()).chain([0]).peekable();
        let (mut stack, mut out) = (vec![0], Vec::new());
        loop {
            let state = &states[*stack.last()?];
            match *state.actions.get(input.peek()?)? {
                Action::Error => return None,
                Action::Reduce(0) => return Some(out),
                Action::Shift(to) => {
                    stack.push(to);
                    input.next();
                }
                Action::Reduce(rule) => {
                    out.push(rule);
                    let left = stack.len() - g.rules[rule].rhs.len();
                    stack = stack[..left].to_vec();
                    stack.push(states[*stack.last()?].gotos[&g.rules[rule].lhs]);
                }
            }
        }
    }

    #[test]
    fn precedence_and_grouping_solve_the_conflicts() {
        let g = grammar(
            "%token N\n%nonassoc '='\n%left '+'\n%left '*'\n%right '^'\n\
             e : N | e '+' e | e '*' e | e '^' e | e '=' e | '(' e ')' ;\n%token '(' ')'",
        );
        let states = build(&g).unwrap();
        assert_eq!(run(&g, &states, "N + N * N").unwrap(), [1, 1, 1, 3, 2]);
        assert_eq!(run(&g, &states, "N + N + N").unwrap(), [1, 1, 2, 1, 2]);
        assert_eq!(run(&g, &states, "N ^ N ^ N").unwrap(), [1, 1, 1, 4, 4]);
        assert!(run(&g, &states, "( N = N )").is_some());
        assert!(run(&g, &states, "N = N = N").is_none());
    }

    #[test]
    fn a_conflict_is_an_error() {
        let g = grammar("%token N '+'\ne : N | e '+' e ;");
        let error = build(&g).unwrap_err();
        assert!(error.contains("before '+'") && error.contains("e : e '+' e"), "{error}");
        let g = grammar("%token N\ns : a | b ;\na : N ;\nb : N ;");
        assert!(build(&g).unwrap_err().contains("a : N"));
    }

    #[test]
    fn a_grammar_that_needs_the_tokens_of_its_context_is_accepted() {
        // LALR(1) and not SLR(1): `=` follows r, but not after the first l.
        let g = grammar("%token ID '=' '*'\ns : l '=' r | r ;\nl : '*' r | ID ;\nr : l ;");
        let states = build(&g).unwrap();
        assert!(run(&g, &states, "* ID = ID").is_some());
        assert!(run(&g, &states, "ID = ID = ID").is_none());
    }

    #[test]
    fn empty_rules_look_ahead() {
        let g = grammar("%token A B C D\ns : x y z C ;\nx : | A ;\ny : | B ;\nz : | z D ;");
        let states = build(&g).unwrap();
        for input in ["C", "A C", "B C", "A B D D C", "A D C"] {
            assert!(run(&g, &states, input).is_some(), "{input}");
        }
        assert!(run(&g, &states, "B B C").is_none());
    }
}
