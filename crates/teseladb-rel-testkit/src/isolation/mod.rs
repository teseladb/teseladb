//! Translated from src/test/isolation/isolationtester.c and src/interfaces/libpq/fe-print.c of the reference (see NOTICE).
//!
//! Runs the cases of its battery with several sessions (033 SC-001): a file says what each session does and in which
//! orders, and what comes out is compared with the expected text.

mod spec;
#[cfg(test)]
mod tests;

use std::fmt::Write;

pub use spec::{Actor, Blocker, Place, Planned, Spec, Step};

/// What a statement answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It is done.
    Done,
    /// Rows, with the names of their columns.
    Rows(Vec<String>, Vec<Vec<Option<String>>>),
    /// It failed: how serious it is and the message.
    Failed(String, String),
}

/// A message another session sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notified {
    /// The channel.
    pub channel: String,
    /// What it says.
    pub payload: String,
    /// The session that sent it.
    pub from: usize,
}

/// The sessions a case runs over.
pub trait Sessions {
    /// Runs statements to the end in a session, or in one that is none of the case, and gives what they answer.
    fn run(&mut self, session: Option<usize>, sql: &str) -> Vec<Answer>;
    /// Starts a step in a session.
    fn send(&mut self, session: usize, sql: &str);
    /// Lets the sessions go on until the step of one ends, and gives what its statements answer. With `may_wait`, `None`
    /// as soon as it waits for a lock that another session of the case has.
    fn answers(&mut self, session: usize, may_wait: bool) -> Option<Vec<Answer>>;
    /// The notices a session got, each with how serious it is before it.
    fn notices(&mut self, session: usize) -> Vec<String>;
    /// The messages of others that a session got.
    fn notified(&mut self, _session: usize) -> Vec<Notified> {
        Vec::new()
    }
}

/// Whether a column is written to the right: every value looks like a number.
fn numbers(rows: &[Vec<Option<String>>], column: usize) -> bool {
    let number = |text: &str| {
        text.chars().all(|c| matches!(c, '0'..='9' | '.' | 'E' | 'e' | ' ' | '-'))
            && !text.starts_with(['E', 'e'])
            && text.ends_with(|c: char| c.is_ascii_digit())
    };
    rows.iter().filter_map(|r| r[column].as_deref()).all(|v| v.is_empty() || number(v))
}

/// Rows as this client writes them.
pub fn table(columns: &[String], rows: &[Vec<Option<String>>]) -> String {
    let widths: Vec<usize> = (0..columns.len())
        .map(|i| {
            let value = |r: &Vec<Option<String>>| r[i].as_ref().map_or(0, String::len);
            rows.iter().map(value).max().unwrap_or(0).max(columns[i].len())
        })
        .collect();
    let right: Vec<bool> = (0..columns.len()).map(|i| numbers(rows, i)).collect();
    let line = |values: Vec<&str>| {
        let cells = values.iter().enumerate().map(|(i, v)| {
            // The width counts bytes.
            let blank = " ".repeat(widths[i].saturating_sub(v.len()));
            if right[i] { blank + v } else { format!("{v}{blank}") }
        });
        cells.collect::<Vec<_>>().join("|") + "\n"
    };
    let mut out = String::new();
    if !columns.is_empty() {
        out += &line(columns.iter().map(String::as_str).collect());
        out += &widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("+");
        out.push('\n');
        for row in rows {
            out += &line(row.iter().map(|v| v.as_deref().unwrap_or("")).collect());
        }
    }
    let plural = if rows.len() == 1 { "" } else { "s" };
    let _ = writeln!(out, "({} row{plural})\n", rows.len());
    out
}

/// A step under way.
struct Active {
    planned: Planned,
    /// How many notices each session it waits for has to have.
    notices: Vec<usize>,
    /// What it answered, while something else has to happen before it is told.
    answers: Option<Vec<Answer>>,
}

struct Run<'a> {
    spec: &'a Spec,
    sessions: &'a mut dyn Sessions,
    out: String,
    active: Vec<Option<Active>>,
    notices: Vec<usize>,
}

/// Runs a case and gives what the client writes.
///
/// # Errors
///
/// A setup failed, or the steps of an order wait for one another.
pub fn run(spec: &Spec, sessions: &mut dyn Sessions) -> Result<String, String> {
    let count = spec.sessions.len();
    let mut run = Run {
        spec,
        sessions,
        out: String::new(),
        active: (0..count).map(|_| None).collect(),
        notices: vec![0; count],
    };
    for name in spec.unused() {
        let _ = writeln!(run.out, "unused step name: {name}");
    }
    let _ = writeln!(run.out, "Parsed test spec with {count} sessions");
    spec.orders().iter().try_for_each(|order| run.order(order))?;
    Ok(run.out)
}

impl Run<'_> {
    /// Runs what comes before or after an order. Only the last answer is written.
    fn around(&mut self, session: Option<usize>, sql: &str, what: &str) -> Result<(), String> {
        let answers = self.sessions.run(session, sql);
        if let Some(session) = session {
            self.tell_notices(session);
        }
        match answers.last() {
            Some(Answer::Rows(columns, rows)) => self.out += &table(columns, rows),
            Some(Answer::Failed(severity, message)) => {
                let of = session.map(|s| format!(" of session {}", self.spec.sessions[s].name));
                let of = of.unwrap_or_default();
                return Err(format!("{what}{of} failed: {severity}:  {message}\n"));
            }
            Some(Answer::Done) | None => {}
        }
        Ok(())
    }

    fn order(&mut self, order: &[Planned]) -> Result<(), String> {
        let spec = self.spec;
        let names: Vec<_> = order.iter().map(|p| spec.step(p.step).name.as_str()).collect();
        let _ = writeln!(self.out, "\nstarting permutation: {}", names.join(" "));
        spec.setups.iter().try_for_each(|sql| self.around(None, sql, "setup"))?;
        for (i, actor) in spec.sessions.iter().enumerate() {
            if let Some(sql) = &actor.setup {
                self.around(Some(i), sql, "setup")?;
            }
        }
        let mut waiting: Vec<usize> = Vec::new();
        for planned in order {
            let (session, _) = planned.step;
            while self.active[session].is_some() {
                let before = (waiting.len(), self.notices.clone());
                if self.complete(session, false, true) {
                    waiting.retain(|s| *s != session);
                }
                self.complete_all(&mut waiting, true);
                if self.active[session].is_some() && before == (waiting.len(), self.notices.clone())
                {
                    return Err(self.stuck());
                }
            }
            self.sessions.send(session, &spec.step(planned.step).sql);
            let notices = planned.blockers.iter().map(|b| match b {
                Blocker::Notices((other, _), n) => self.notices[*other] + n,
                _ => 0,
            });
            let notices = notices.collect();
            self.active[session] =
                Some(Active { planned: planned.clone(), notices, answers: None });
            let done = self.complete(session, true, false);
            self.complete_all(&mut waiting, true);
            if !done {
                waiting.push(session);
            }
        }
        self.complete_all(&mut waiting, false);
        if !waiting.is_empty() {
            return Err(self.stuck());
        }
        for (i, actor) in spec.sessions.iter().enumerate() {
            if let Some(sql) = &actor.teardown {
                self.after(Some(i), sql);
            }
        }
        if let Some(sql) = &spec.teardown {
            self.after(None, sql);
        }
        Ok(())
    }

    /// Runs what comes after an order, which goes on if it fails.
    fn after(&mut self, session: Option<usize>, sql: &str) {
        if let Err(e) = self.around(session, sql, "teardown") {
            self.out += &e;
        }
    }

    fn stuck(&self) -> String {
        let active = self.active.iter().flatten().map(|a| &*self.spec.step(a.planned.step).name);
        let active = active.collect::<Vec<_>>().join(" ");
        format!("{}\nthese steps wait for one another: {active}", self.out)
    }

    /// Looks at the steps that wait, again while one of those that wait for another may go on for what came of the rest.
    fn complete_all(&mut self, waiting: &mut Vec<usize>, may_wait: bool) {
        loop {
            let before = (waiting.len(), self.notices.clone());
            let mut blocked = false;
            for session in std::mem::take(waiting) {
                if !self.complete(session, may_wait, true) {
                    let active = self.active[session].as_ref();
                    blocked |= active.is_some_and(|a| !a.planned.blockers.is_empty());
                    waiting.push(session);
                }
            }
            if !blocked || before == (waiting.len(), self.notices.clone()) {
                return;
            }
        }
    }

    /// Whether the step of a session is done, and then it is told. `again` when it was told as waiting before.
    fn complete(&mut self, session: usize, may_wait: bool, again: bool) -> bool {
        let Some(mut active) = self.active[session].take() else { return true };
        let step = self.spec.step(active.planned.step);
        let once = !again && active.planned.blockers.contains(&Blocker::Once);
        if !once && active.answers.is_none() {
            active.answers = self.sessions.answers(session, may_wait);
            self.tell_notices(session);
        }
        if once || active.answers.is_none() || self.has_blocker(&active) {
            if !again {
                let _ = writeln!(self.out, "step {}: {} <waiting ...>", step.name, step.sql);
            }
            self.active[session] = Some(active);
            return false;
        }
        let what = if again { "<... completed>" } else { step.sql.as_str() };
        let _ = writeln!(self.out, "step {}: {what}", step.name);
        for answer in active.answers.into_iter().flatten() {
            match answer {
                Answer::Done => {}
                Answer::Rows(columns, rows) => self.out += &table(&columns, &rows),
                Answer::Failed(severity, message) => {
                    let _ = writeln!(self.out, "{severity}:  {message}");
                }
            }
        }
        for n in self.sessions.notified(session) {
            let (to, from) = (&self.spec.sessions[session].name, &self.spec.sessions[n.from].name);
            let what = format!("NOTIFY \"{}\" with payload \"{}\"", n.channel, n.payload);
            let _ = writeln!(self.out, "{to}: {what} from {from}");
        }
        true
    }

    fn tell_notices(&mut self, session: usize) {
        for notice in self.sessions.notices(session) {
            let _ = writeln!(self.out, "{}: {notice}", self.spec.sessions[session].name);
            self.notices[session] += 1;
        }
    }

    fn has_blocker(&self, active: &Active) -> bool {
        active.planned.blockers.iter().zip(&active.notices).any(|(blocker, target)| match blocker {
            Blocker::Once => false,
            Blocker::Step(at) => self.active[at.0].as_ref().is_some_and(|a| a.planned.step == *at),
            Blocker::Notices((session, _), _) => self.notices[*session] < *target,
        })
    }
}
