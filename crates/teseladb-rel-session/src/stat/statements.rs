//! The tables of `pg_stat_statements` as a session reaches them: it keeps what it ran since it last waited for its client,
//! then its node adds it to its own, and whoever reads puts together those of every node.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_ext::stat_statements::{self, Reset, Statements, Tables};
use teseladb_rel_types::ids::parse_bool;

use crate::node::{Answer, Ask, activity, peers};

/// What the session ran and its node does not have yet.
struct Own(RefCell<Statements>);

/// The slot of what the session ran.
#[derive(Default)]
struct Slot(Option<Rc<Own>>);

impl Tables for Own {
    fn own(&self) -> &RefCell<Statements> {
        &self.0
    }

    fn all(&self, s: &mut Session) -> SqlResult<Statements> {
        flush(s);
        let mut all: Option<Statements> = None;
        for of_it in ask(s, None)? {
            match &mut all {
                Some(all) => all.join(of_it),
                None => all = Some(of_it),
            }
        }
        Ok(all.unwrap_or_else(|| Statements::new(s.env().now())))
    }

    fn reset(&self, s: &mut Session, reset: &Reset) -> SqlResult<()> {
        flush(s);
        ask(s, Some(*reset)).map(drop)
    }
}

/// Follows the statements of a session.
pub(crate) fn install(s: &mut Session) {
    let own = Rc::new(Own(RefCell::new(Statements::new(s.env().now()))));
    s.slot::<Slot>().0 = Some(own.clone());
    stat_statements::install(s, own);
}

/// Gives the node what the session ran.
pub(super) fn flush(s: &mut Session) {
    let Some(own) = s.slot::<Slot>().0.clone() else { return };
    if own.0.borrow().iter().next().is_none() {
        return;
    }
    let (max, now) = (stat_statements::most(s), s.env().now());
    let ran = own.0.replace(Statements::new(now));
    activity::note(s, |a| a.statements = Some((ran, max)));
}

/// Whether a node with these settings keeps what it ran while it is stopped.
#[must_use]
pub fn are_kept(settings: &[(String, String)]) -> bool {
    let given = settings.iter().rfind(|(name, _)| name.eq_ignore_ascii_case(stat_statements::SAVE));
    given.is_none_or(|(_, value)| parse_bool(value) != Some(false))
}

/// Asks every node for its table, after it forgets something of it if that is what is asked.
fn ask(s: &mut Session, reset: Option<Reset>) -> SqlResult<Vec<Statements>> {
    let answers = peers(s)?.ask(&Ask::Statements(reset))?;
    let table = |answer| match answer {
        Answer::Statements(table) => Ok(table),
        other => Err(SqlError::internal(format!("unexpected answer {other:?}"))),
    };
    answers.into_iter().map(table).collect()
}
