//! The states as arrays: the rows that fit in each other's holes share one table.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::automaton::{Action, State};
use crate::grammar::Grammar;

/// The base of a row without entries.
pub const NO_ROW: i32 = i32::MIN;
/// The entry that accepts the input.
pub const ACCEPT: i16 = i16::MIN;
/// The entry of an error.
const ERROR: i16 = 0;

/// The arrays of a parser.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tables {
    /// The rule each state reduces when its row says nothing; 0 is an error.
    pub defaults: Vec<i16>,
    /// Where the row of each state starts, or `NO_ROW`: such a state reduces without looking at a token.
    pub base: Vec<i32>,
    /// Where each nonterminal goes most times.
    pub goto_defaults: Vec<i16>,
    /// Where the row of each nonterminal starts, by state.
    pub goto_base: Vec<i32>,
    /// The entries: a state from 1 to read the token, a rule in negative to reduce, 0 to fail and `ACCEPT`.
    pub table: Vec<i16>,
    /// Whose each entry is: the token or the state, or -1.
    pub check: Vec<i16>,
    /// The nonterminal of each rule, from 0.
    pub lhs: Vec<i16>,
    /// How many symbols each rule has.
    pub size: Vec<u8>,
    /// Whether each rule leaves the depth of the tree as it is.
    pub flat: Vec<bool>,
}

/// The entries of a state or of a nonterminal, by token or by state.
type Row = Vec<(usize, i16)>;

fn narrow<T, U: TryFrom<T>>(n: T) -> Result<U, String> {
    U::try_from(n).map_err(|_| "the grammar is too large for its tables".to_owned())
}

/// The value that comes most times, the least of them.
fn most_common(values: impl Iterator<Item = i16>) -> Option<i16> {
    let mut count: BTreeMap<i16, usize> = BTreeMap::new();
    values.for_each(|v| *count.entry(v).or_default() += 1);
    count.into_iter().rev().max_by_key(|(_, n)| *n).map(|(v, _)| v)
}

/// Where the rows start in the table they share, its entries and whose each one is.
type Packed = (Vec<i32>, Vec<i16>, Vec<i16>);

/// Puts the rows in one table, the longest first, each one at the first place where it fits.
fn pack(rows: &[Row]) -> Result<Packed, String> {
    let mut order: Vec<usize> = (0..rows.len()).filter(|r| !rows[*r].is_empty()).collect();
    order.sort_by_key(|r| (Reverse(rows[*r].len()), *r));
    let (mut base, mut table, mut check) = (vec![NO_ROW; rows.len()], Vec::new(), Vec::new());
    let mut placed: HashMap<&Row, i32> = HashMap::new();
    let mut taken = HashSet::new();
    let mut first_free = 0usize;
    for r in order {
        let row = &rows[r];
        if let Some(at) = placed.get(row) {
            base[r] = *at;
            continue;
        }
        while check.get(first_free).is_some_and(|c| *c >= 0) {
            first_free += 1;
        }
        let keys = row.iter().map(|(k, _)| narrow(*k)).collect::<Result<Vec<i32>, String>>()?;
        let free = |place: usize| check.get(place).is_none_or(|c: &i16| *c < 0);
        let mut at = narrow::<_, i32>(first_free)? - keys[0];
        while taken.contains(&at) || !keys.iter().all(|k| usize::try_from(at + k).is_ok_and(free)) {
            at += 1;
        }
        for (key, (_, value)) in keys.iter().zip(row) {
            let place = narrow::<_, usize>(at + key)?;
            if table.len() <= place {
                table.resize(place + 1, ERROR);
                check.resize(place + 1, -1);
            }
            table[place] = *value;
            check[place] = narrow(*key)?;
        }
        taken.insert(at);
        placed.insert(row, at);
        base[r] = at;
    }
    Ok((base, table, check))
}

fn entry(action: Action) -> Result<i16, String> {
    Ok(match action {
        Action::Error => ERROR,
        Action::Reduce(0) => ACCEPT,
        Action::Reduce(rule) => -narrow::<_, i16>(rule)?,
        Action::Shift(to) => narrow(to)?,
    })
}

/// The arrays of some states.
pub fn build(g: &Grammar, states: &[State]) -> Result<Tables, String> {
    let mut defaults = Vec::new();
    let mut rows: Vec<Row> = Vec::new();
    for state in states {
        let row = state.actions.iter().map(|(t, a)| Ok((*t, entry(*a)?)));
        let row = row.collect::<Result<Row, String>>()?;
        let reductions = row.iter().map(|(_, a)| *a).filter(|a| *a < 0 && *a != ACCEPT);
        let default = most_common(reductions);
        defaults.push(-default.unwrap_or(0));
        rows.push(row.into_iter().filter(|(_, a)| Some(*a) != default).collect());
    }
    let mut goto_defaults = Vec::new();
    for symbol in g.terminals..g.symbols.len() {
        let mut column = Row::new();
        for (i, state) in states.iter().enumerate() {
            if let Some(to) = state.gotos.get(&symbol) {
                column.push((i, narrow(*to)?));
            }
        }
        let default = most_common(column.iter().map(|(_, to)| *to)).unwrap_or(0);
        goto_defaults.push(default);
        rows.push(column.into_iter().filter(|(_, to)| *to != default).collect());
    }
    let (mut base, table, check) = pack(&rows)?;
    let goto_base = base.split_off(states.len());
    let lhs = g.rules.iter().map(|r| narrow(r.lhs - g.terminals)).collect::<Result<_, _>>()?;
    let size = g.rules.iter().map(|r| narrow(r.rhs.len())).collect::<Result<_, _>>()?;
    let flat = g.rules.iter().map(|r| r.flat).collect();
    Ok(Tables { defaults, base, goto_defaults, goto_base, table, check, lhs, size, flat })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automaton;
    use crate::automaton::tests::grammar;

    fn at(t: &Tables, base: i32, key: usize) -> Option<i16> {
        let place = usize::try_from(base.checked_add(i32::try_from(key).ok()?)?).ok()?;
        (usize::try_from(*t.check.get(place)?).ok()? == key).then(|| t.table[place])
    }

    #[test]
    fn the_arrays_say_what_the_states_say() {
        let g = grammar(
            "%token N A ',' '(' ')'\n%nonassoc '='\n%left '+'\n%left '*'\n\
             s : l | e ;\nl : A e | l ',' A e ;\ne : N | e '+' e | e '*' e | e '=' e | '(' e ')' ;",
        );
        let states = automaton::build(&g).unwrap();
        let t = build(&g, &states).unwrap();
        for (i, state) in states.iter().enumerate() {
            for token in 0..g.terminals {
                let got = at(&t, t.base[i], token).unwrap_or(-t.defaults[i]);
                match state.actions.get(&token) {
                    // A default reduction before an error only delays it.
                    None => assert!(got == ERROR || got == -t.defaults[i]),
                    Some(action) => assert_eq!(got, entry(*action).unwrap()),
                }
            }
            for (symbol, to) in &state.gotos {
                let n = symbol - g.terminals;
                let got = at(&t, t.goto_base[n], i).unwrap_or(t.goto_defaults[n]);
                assert_eq!(usize::try_from(got).unwrap(), *to);
            }
        }
    }
}
