//! The answers to the HTTP requests that another node forwards and that take longer than a request between nodes may wait
//! (019 FR-008, 036 FR-013), as the next rows of a statement do. Whoever forwards one gives it a number and asks again with it
//! until the answer is there; meanwhile the request runs here. It stops when the client leaves, which the other node says, or
//! when that node does not ask again.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_io::engine::answer::{self, Receiver, RecvTimeoutError};
use teseladb_io::engine::wait;

use crate::engine_jobs::spawn_or_run;

/// The header with the number of a forwarded request. A node of another version answers once, as without it.
const NUMBER: &str = "teseladb-forwarded";
/// What comes before the number when the client left.
const LEFT: &str = "left ";
/// The status that says that the request still runs: whoever forwarded it asks again.
const STILL_RUNS: u16 = 102;
/// How long a node looks for the answer before it says that the request still runs. The wait of a request between nodes is
/// longer.
const LOOK: Duration = Duration::from_secs(1);
/// How long an answer waits for somebody to ask for it.
const KEPT: Duration = Duration::from_secs(30);
/// How often a request that nobody asks for is looked at.
const WATCH: Duration = Duration::from_secs(1);

/// A request that runs.
struct Late {
    /// Where its answer comes; nothing while somebody waits for it.
    answer: Option<Receiver<Vec<u8>>>,
    given_up: Arc<AtomicBool>,
    asked: Instant,
}

/// The forwarded requests that did not answer yet, by their number.
#[derive(Clone, Default)]
pub(crate) struct LateAnswers(Arc<Mutex<HashMap<String, Late>>>);

/// `request` with its number, for another node.
pub(crate) fn numbered(request: &Request, number: &str) -> Request {
    let mut request = plain(request);
    request.headers.push((NUMBER.to_owned(), number.to_owned()));
    request
}

/// `request` when its client left.
pub(crate) fn left(request: &Request, number: &str) -> Request {
    numbered(request, &format!("{LEFT}{number}"))
}

/// Whether an answer says that the request still runs.
pub(crate) fn still_runs(answer: &Response) -> bool {
    answer.status == STILL_RUNS
}

/// The request without a number: a client gives none.
fn plain(request: &Request) -> Request {
    let mut request = request.clone();
    request.headers.retain(|(name, _)| !name.eq_ignore_ascii_case(NUMBER));
    request
}

fn wait_answer() -> Response {
    Response { status: STILL_RUNS, headers: Vec::new(), body: Vec::new() }
}

impl LateAnswers {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Late>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The answer to a request, which `run` gives. It starts with the first request of a number, and those that come after
    /// wait for it.
    pub(crate) fn answer(
        &self,
        request: &Request,
        encode: fn(&Response) -> Vec<u8>,
        run: impl FnOnce(&Request, &Arc<AtomicBool>) -> Vec<u8> + 'static,
    ) -> Vec<u8> {
        let given = request.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case(NUMBER));
        let Some(number) = given.map(|(_, number)| number.clone()) else {
            return run(request, &Arc::default());
        };
        if let Some(number) = number.strip_prefix(LEFT) {
            self.leave(number);
            return encode(&wait_answer());
        }
        let known = self.lock().get_mut(&number).map(|late| late.answer.take());
        let is_new = known.is_none();
        let answer = match known {
            Some(Some(answer)) => answer,
            // The same request twice: only the first one has the answer.
            Some(None) => return Vec::new(),
            None => {
                let (tell, answer) = answer::channel();
                let given_up = Arc::<AtomicBool>::default();
                let (request, stop) = (plain(request), given_up.clone());
                let late = Late { answer: None, given_up, asked: Instant::now() };
                self.lock().insert(number.clone(), late);
                spawn_or_run(move || {
                    // Nobody may be there any more.
                    let _ = tell.send(run(&request, &stop));
                });
                answer
            }
        };
        let came = answer.recv_timeout(LOOK);
        if came == Err(RecvTimeoutError::Timeout) {
            if let Some(late) = self.lock().get_mut(&number) {
                (late.answer, late.asked) = (Some(answer), Instant::now());
            }
            if is_new {
                self.watch(number);
            }
            return encode(&wait_answer());
        }
        self.lock().remove(&number);
        came.unwrap_or_default()
    }

    fn leave(&self, number: &str) {
        if let Some(late) = self.lock().remove(number) {
            late.given_up.store(true, Ordering::Relaxed);
        }
    }

    /// Stops the request if nobody asks for it.
    fn watch(&self, number: String) {
        let all = self.clone();
        spawn_or_run(move || {
            loop {
                wait::sleep(WATCH);
                let asked = match all.lock().get(&number) {
                    Some(late) => late.answer.is_none() || late.asked.elapsed() < KEPT,
                    None => return,
                };
                if !asked {
                    return all.leave(&number);
                }
            }
        });
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn encode(r: &Response) -> Vec<u8> {
        r.status.to_string().into_bytes()
    }

    #[test]
    fn a_request_runs_once_without_its_number_and_answers_who_asks() {
        let late = LateAnswers::default();
        let request = Request::new("GET", "/v1/cursors/1.2").header("Accept", "a");
        let run = |r: &Request, _: &Arc<AtomicBool>| format!("{:?}", r.headers).into_bytes();
        let alone = late.answer(&request, encode, run);
        assert_eq!(late.answer(&numbered(&request, "7"), encode, run), alone);
        // That of a client is taken out.
        assert_eq!(numbered(&numbered(&request, "7"), "8"), numbered(&request, "8"));
        assert!(late.lock().is_empty());
    }

    #[test]
    fn a_client_that_left_stops_its_request() {
        let late = LateAnswers::default();
        let (_tell, answer) = answer::channel();
        let given_up = Arc::<AtomicBool>::default();
        let kept = Late { answer: Some(answer), given_up: given_up.clone(), asked: Instant::now() };
        late.lock().insert("7".into(), kept);
        let request = left(&Request::new("GET", "/"), "7");
        assert_eq!(late.answer(&request, encode, |_, _| panic!("it runs")), b"102");
        assert!(given_up.load(Ordering::Relaxed) && late.lock().is_empty());
    }
}
