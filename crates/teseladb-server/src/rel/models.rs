//! The models that the sessions of a connection run (038 FR-006): those of the catalog of the node, looked up again for each
//! message, with the time its statements have and their lines in the audit.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use teseladb_rel_core::{HashMap, Oid, Session, SqlResult};
use teseladb_rel_search::{Models, SessionModels, Use};
use teseladb_rel_session::limits::{holds_nobody_back, tokens_per_second};
use teseladb_rel_session::stat::meter;

use super::audit::Trail;
use super::random;
use crate::node_client::NodeClient;
use crate::node_handle::NodeHandle;
use crate::statement_models::StatementModels;
use crate::statement_watch::Watch;

/// The longest a session sleeps before it looks whether its statement has to stop.
const NAP: Duration = Duration::from_millis(100);

/// The tokens that the databases of a node embed (036 FR-016): until when each one paid for those it took.
#[derive(Default)]
pub(super) struct Tokens(Mutex<HashMap<Oid, Instant>>);

impl Tokens {
    /// How long a database waits, at a moment, before it embeds another text.
    fn wait(&self, database: Oid, now: Instant) -> Duration {
        let paid = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        paid.get(&database).map_or(Duration::ZERO, |until| until.saturating_duration_since(now))
    }

    /// Counts what a database embedded, at so many tokens a second.
    fn spend(&self, database: Oid, tokens: u64, rate: u64, now: Instant) {
        let mut paid = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let since = paid.get(&database).map_or(now, |until| (*until).max(now));
        paid.insert(database, since + Duration::from_secs_f64(tokens as f64 / rate.max(1) as f64));
    }
}

/// The models of a connection.
pub(super) struct NodeModels {
    handle: NodeHandle,
    /// How its statements look at their session while they wait for a model.
    watch: Rc<Watch>,
    /// What the databases of the node embedded.
    tokens: Arc<Tokens>,
    /// The database of the text that goes next, and how many tokens a second it has, if it has a limit.
    pays: Option<(Oid, u64)>,
    /// Whether its client is a superuser, who alone uses the models of a provider.
    superuser: bool,
    trail: Option<Rc<Trail>>,
    /// When the statement has to end.
    until: Option<Instant>,
    /// Those of the message that runs.
    current: Option<StatementModels<NodeClient>>,
}

impl NodeModels {
    /// Gives a session its models.
    pub(super) fn install(
        s: &mut Session,
        handle: NodeHandle,
        tokens: Arc<Tokens>,
    ) -> Rc<RefCell<NodeModels>> {
        let env = s.env();
        let models = Rc::new(RefCell::new(NodeModels {
            handle,
            watch: Rc::new(Watch::new(move || env.check())),
            tokens,
            pays: None,
            superuser: false,
            trail: None,
            until: None,
            current: None,
        }));
        s.slot::<SessionModels>().0 = Some(models.clone());
        models
    }

    /// The client of the connection proved who it is.
    pub(super) fn belong(&mut self, superuser: bool, trail: Option<Rc<Trail>>) {
        (self.superuser, self.trail) = (superuser, trail);
        self.current = None;
    }

    /// Another message starts, whose statements have some milliseconds, or as many as they need for 0.
    pub(super) fn renew(&mut self, limit: i64) {
        let limit = u64::try_from(limit).ok().filter(|limit| *limit > 0);
        self.until = limit.and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms)));
        self.current = None;
    }

    fn with<T>(
        &mut self,
        run: impl FnOnce(&mut StatementModels<NodeClient>) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let (handle, until, superuser) = (&self.handle, self.until, self.superuser);
        let watch = &self.watch;
        let models = self.current.get_or_insert_with(|| {
            let client = NodeClient::new(handle.clone(), u64::from_le_bytes(random()));
            let client = client.ending_at(until).watched(watch.clone());
            StatementModels::new(client, superuser).watched(watch.clone())
        });
        let went = run(models);
        let audited = models.site().take_audited();
        if let Some(trail) = &self.trail {
            trail.used(&audited);
        }
        went
    }
}

impl Models for NodeModels {
    fn dimensions(&mut self, model: &str) -> SqlResult<usize> {
        self.with(|models| models.dimensions(model))
    }

    fn turn(&mut self, s: &mut Session) -> SqlResult<()> {
        let rate = tokens_per_second(s)?;
        self.pays = (rate > 0).then_some((s.database, rate));
        // Whoever has rows locked would have others wait too: what it embeds is paid by the texts after it.
        if rate == 0 || !holds_nobody_back(s) {
            return Ok(());
        }
        loop {
            s.env().check()?;
            let left = self.tokens.wait(s.database, Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            let nap = left.min(NAP).max(Duration::from_millis(1));
            s.env().sleep(u64::try_from(nap.as_micros()).unwrap_or(u64::MAX))?;
        }
    }

    fn paid(&mut self, s: &mut Session) {
        let tokens = self.current.as_ref().map_or(0, StatementModels::tokens);
        meter::embedded(s, tokens);
        if let Some((database, rate)) = self.pays.take() {
            self.tokens.spend(database, tokens, rate, Instant::now());
        }
    }

    fn embed(&mut self, model: &str, text: &str, what_for: Use) -> SqlResult<Vec<f32>> {
        self.with(|models| models.embed(model, text, what_for))
    }

    fn rerank(&mut self, model: &str, query: &str, text: &str) -> SqlResult<f64> {
        self.with(|models| models.rerank(model, query, text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_waits_for_the_tokens_it_took() {
        let (tokens, start) = (Tokens::default(), Instant::now());
        let second = Duration::from_secs(1);
        assert_eq!(tokens.wait(Oid(5), start), Duration::ZERO);
        tokens.spend(Oid(5), 20, 10, start);
        assert_eq!(tokens.wait(Oid(5), start), second * 2);
        assert_eq!(tokens.wait(Oid(6), start), Duration::ZERO, "each one pays its own");
        // Whoever was waiting already goes after.
        tokens.spend(Oid(5), 10, 10, start + second);
        assert_eq!(tokens.wait(Oid(5), start + second), second * 2);
        assert_eq!(tokens.wait(Oid(5), start + second * 3), Duration::ZERO);
        // What was not used is not kept for later.
        tokens.spend(Oid(5), 10, 10, start + second * 60);
        assert_eq!(tokens.wait(Oid(5), start + second * 60), second);
    }
}
