//! Translated from commands/sequence.c of the reference (see NOTICE): the numbers of a sequence. The leader gives them
//! from its memory and writes in the log only one in [`AHEAD`]: after a change of leader the next one starts past what
//! was written, so there may be gaps and never a number twice (033 FR-014).

/// How many numbers go into the log ahead of those given.
pub const AHEAD: i64 = 32;

/// The options of a sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// The first number.
    pub start: i64,
    /// The step, not zero.
    pub increment: i64,
    /// The least.
    pub min: i64,
    /// The greatest.
    pub max: i64,
    /// Whether it begins again after the last.
    pub cycle: bool,
}

/// Where a sequence is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// The last number given, or the next one if none was.
    pub value: i64,
    /// Whether it was given.
    pub called: bool,
}

/// Numbers given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Given {
    /// The first.
    pub first: i64,
    /// The last.
    pub last: i64,
    /// Where the sequence is after them.
    pub state: State,
    /// How many of those in the log are left; the caller writes `logged` when it gives one.
    pub left: i64,
    /// The number to write in the log before answering.
    pub logged: Option<i64>,
}

/// The number after `value`, `None` past the end of one that does not begin again. The second is whether it did.
fn step(o: &Options, value: i64) -> Option<(i64, bool)> {
    let next = value.checked_add(o.increment);
    if o.increment > 0 {
        match next.filter(|n| *n <= o.max) {
            Some(n) => Some((n, false)),
            None => o.cycle.then_some((o.min, true)),
        }
    } else {
        match next.filter(|n| *n >= o.min) {
            Some(n) => Some((n, false)),
            None => o.cycle.then_some((o.max, true)),
        }
    }
}

/// Gives `cache` numbers, less at the end of the sequence; `left` are those of the log not given yet. `None` when there
/// is not even one.
#[must_use]
pub fn next(o: &Options, state: State, left: i64, cache: u32) -> Option<Given> {
    let cache = i64::from(cache.max(1));
    let first = match state.called {
        true => step(o, state.value)?.0,
        false => state.value,
    };
    let (mut last, mut given) = (first, 1);
    // The session counts from the first to the last by the step, so it is not given what comes after beginning again.
    while given < cache {
        match step(o, last) {
            Some((n, false)) => last = n,
            _ => break,
        }
        given += 1;
    }
    let state = State { value: last, called: true };
    if left >= given {
        return Some(Given { first, last, state, left: left - given, logged: None });
    }
    let (mut logged, mut ahead) = (last, 0);
    while ahead < AHEAD {
        match step(o, logged) {
            Some((n, false)) => logged = n,
            _ => break,
        }
        ahead += 1;
    }
    Some(Given { first, last, state, left: ahead, logged: Some(logged) })
}

/// The bytes of a state, as the key of the sequence keeps it.
#[must_use]
pub fn encode(state: State) -> Vec<u8> {
    let mut out = state.value.to_be_bytes().to_vec();
    out.push(u8::from(state.called));
    out
}

/// Reads what [`encode`] wrote.
#[must_use]
pub fn decode(bytes: &[u8]) -> Option<State> {
    let (value, called) = bytes.split_first_chunk::<8>()?;
    Some(State { value: i64::from_be_bytes(*value), called: *called.first()? != 0 })
}
