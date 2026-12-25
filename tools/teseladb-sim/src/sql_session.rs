//! A session of the relational layer in the simulator (027 FR-013). Its code calls the services and waits for them inside
//! the call, as it does on a node, where a statement has a stack of its own and gives the core up. Here each session has a
//! thread of the system, and one thread runs at a time: the simulator's stands still while a session runs, and a session
//! stands still from what it asks until the simulator answers. The simulator picks who goes on, so a seed gives one order.

use std::cell::Cell;
use std::fmt;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{Builder, JoinHandle};

/// What a session did with its turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step<Q, R> {
    /// It waits for the answer to this.
    Ask(Q),
    /// It ended with this.
    Done(R),
    /// It panicked with this message.
    Panicked(String),
}

/// The simulator closed the session while it waited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closed;

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the simulator closed the session")
    }
}

impl std::error::Error for Closed {}

/// The session's end: what its services ask with.
pub struct Link<Q, A> {
    asks: Box<dyn Fn(Q) -> bool>,
    answers: Receiver<A>,
    stack_start: usize,
    stack_size: usize,
    closed: Cell<bool>,
}

impl<Q, A> Link<Q, A> {
    /// Asks the simulator and waits. After `Closed` every other question is `Closed` too.
    pub fn ask(&self, question: Q) -> Result<A, Closed> {
        if self.closed.get() || !(self.asks)(question) {
            self.closed.set(true);
            return Err(Closed);
        }
        self.answers.recv().map_err(|_| {
            self.closed.set(true);
            Closed
        })
    }

    /// Whether the session knows that the simulator closed it.
    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    /// The bytes of stack left, for `Env::stack_left`.
    pub fn stack_left(&self) -> usize {
        self.stack_size.saturating_sub(self.stack_start.saturating_sub(stack_place()))
    }
}

/// About where the stack is now.
#[inline(never)]
fn stack_place() -> usize {
    let here = 0u8;
    std::ptr::from_ref(std::hint::black_box(&here)).addr()
}

/// The simulator's end of a session. Dropping it closes the session and waits for its thread.
pub struct SimSession<Q, A, R> {
    answers: Option<Sender<A>>,
    steps: Receiver<Step<Q, R>>,
    thread: Option<JoinHandle<()>>,
}

impl<Q: Send + 'static, A: Send + 'static, R: Send + 'static> SimSession<Q, A, R> {
    /// Starts a session with a stack of `stack_size` bytes and runs it until it first asks or ends. `body` makes on the
    /// session's thread everything that cannot change threads.
    pub fn start(
        stack_size: usize,
        body: impl FnOnce(Link<Q, A>) -> R + Send + 'static,
    ) -> std::io::Result<(SimSession<Q, A, R>, Step<Q, R>)> {
        let (step_out, steps) = channel();
        let (answers, answers_in) = channel();
        let thread = Builder::new()
            .name("sim-sql-session".to_owned())
            .stack_size(stack_size)
            .spawn(move || {
                let asks = step_out.clone();
                let link = Link {
                    asks: Box::new(move |q| asks.send(Step::Ask(q)).is_ok()),
                    answers: answers_in,
                    stack_start: stack_place(),
                    stack_size,
                    closed: Cell::new(false),
                };
                // The simulator may be gone already, and then nobody reads how the session ended.
                let _ = step_out.send(Step::Done(body(link)));
            })?;
        let mut session = SimSession { answers: Some(answers), steps, thread: Some(thread) };
        let step = session.step();
        Ok((session, step))
    }

    /// Answers what the session asked and runs it until it asks again or ends.
    ///
    /// # Panics
    ///
    /// When the session had ended: the simulator answers what was asked, once.
    pub fn answer(&mut self, answer: A) -> Step<Q, R> {
        let sent = self.answers.as_ref().is_some_and(|a| a.send(answer).is_ok());
        assert!(sent, "an answer to a session that had ended");
        self.step()
    }

    fn step(&mut self) -> Step<Q, R> {
        self.steps.recv().unwrap_or_else(|_| Step::Panicked(self.panic_message()))
    }

    fn panic_message(&mut self) -> String {
        let Some(Err(panic)) = self.thread.take().map(JoinHandle::join) else {
            return "the session ended without a result".to_owned();
        };
        panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|m| (*m).to_owned()))
            .unwrap_or_else(|| "a panic without a message".to_owned())
    }
}

impl<Q, A, R> Drop for SimSession<Q, A, R> {
    fn drop(&mut self) {
        self.answers = None;
        if let Some(thread) = self.thread.take() {
            // A panic while the session closes was already told by the panic hook.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use teseladb_types::Rng;

    use super::*;

    const STACK: usize = 1 << 20;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Ask {
        Read(u64),
        Write(u64, u64),
    }

    type Client = SimSession<Ask, u64, u64>;

    /// Four sessions that add to shared counters, reading and writing in turns the seed picks.
    fn trace(seed: u64) -> Vec<(u64, Step<Ask, u64>)> {
        let mut rng = Rng::new(seed);
        let mut store: BTreeMap<u64, u64> = BTreeMap::new();
        let mut out = Vec::new();
        let mut waiting: Vec<(u64, Client, Ask)> = Vec::new();
        for id in 0..4 {
            let (session, step) = Client::start(STACK, move |link| {
                let mut last = 0;
                for i in 0..8 {
                    let key = (id + i) % 3;
                    let Ok(value) = link.ask(Ask::Read(key)) else {
                        return last;
                    };
                    last = value + 1;
                    if link.ask(Ask::Write(key, last)).is_err() {
                        return last;
                    }
                }
                last
            })
            .unwrap();
            out.push((id, step.clone()));
            let Step::Ask(ask) = step else { panic!("{step:?}") };
            waiting.push((id, session, ask));
        }
        while !waiting.is_empty() {
            let turn = rng.range(0, waiting.len() as u64) as usize;
            let (id, mut session, ask) = waiting.swap_remove(turn);
            let answer = match ask {
                Ask::Read(key) => store.get(&key).copied().unwrap_or(0),
                Ask::Write(key, value) => store.insert(key, value).unwrap_or(0),
            };
            let step = session.answer(answer);
            out.push((id, step.clone()));
            if let Step::Ask(ask) = step {
                waiting.push((id, session, ask));
            }
        }
        out
    }

    #[test]
    fn a_seed_gives_one_trace() {
        let first = trace(11);
        let ended = first.iter().filter(|(_, s)| matches!(s, Step::Done(_)));
        assert_eq!(ended.count(), 4);
        for _ in 0..5 {
            assert_eq!(trace(11), first);
        }
        assert!((12..20).any(|seed| trace(seed) != first));
    }

    #[test]
    fn a_closed_session_ends() {
        let (told, end) = channel();
        let (session, step) = Client::start(STACK, move |link| {
            let first = link.ask(Ask::Read(1));
            told.send((first, link.ask(Ask::Read(2)))).unwrap();
            0
        })
        .unwrap();
        assert_eq!(step, Step::Ask(Ask::Read(1)));
        drop(session);
        assert_eq!(end.recv(), Ok((Err(Closed), Err(Closed))));
    }

    #[test]
    fn a_panic_is_a_step() {
        let (mut session, _) = Client::start(STACK, |link| {
            let value = link.ask(Ask::Read(1)).unwrap();
            panic!("the value is {value}");
        })
        .unwrap();
        assert_eq!(session.answer(5), Step::Panicked("the value is 5".to_owned()));
    }

    fn deep(link: &Link<Ask, u64>, levels: u32) -> usize {
        let room = std::hint::black_box([0u8; 1024]);
        let left = if levels == 0 { link.stack_left() } else { deep(link, levels - 1) };
        left - usize::from(std::hint::black_box(room)[0])
    }

    #[test]
    fn the_stack_left_shrinks_with_the_calls() {
        let (_session, step) = Client::start(STACK, |link| {
            let top = link.stack_left();
            assert!(top <= STACK && top > STACK - 65_536, "{top}");
            (top - deep(&link, 100)) as u64
        })
        .unwrap();
        let Step::Done(used) = step else { panic!("{step:?}") };
        assert!((100 * 1024..STACK as u64).contains(&used), "{used}");
    }

    /// The session of the relational layer cannot change threads: it is made on its own.
    #[test]
    fn a_relational_session_runs_on_its_thread() {
        let (mut session, step) = Client::start(4 * STACK, |link| {
            let int = teseladb_rel_core::ids::pg_type::INT4OID;
            let mut kit = teseladb_rel_testkit::Kit::new(&[]);
            let table = kit.table("t", &[("id", int)], &["id"]);
            let columns = link.ask(Ask::Read(0)).unwrap();
            columns + kit.session.relation(table).unwrap().primary_key.len() as u64
        })
        .unwrap();
        assert_eq!(step, Step::Ask(Ask::Read(0)));
        assert_eq!(session.answer(10), Step::Done(11));
    }
}
