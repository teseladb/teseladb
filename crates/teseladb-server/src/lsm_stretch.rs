//! A long stretch of the LSM's background work on a core, said in the log with what it ran (004
//! FR-030, 012 FR-015). A core gives its LSM one step of background work a turn and serves
//! nothing meanwhile: on the one-node load a stretch held its core for 131 to 524 ms a few
//! times a run (runs n9c and n9), every operation of its ranges waited behind it, and the stage
//! that times the stretches does not say which work it was.

use std::time::Duration;

use teseladb_lsm::StepRan;

use crate::log::Pending;

/// From how long a stretch is said: most take microseconds, and one in a thousand a millisecond.
pub const LONG_STRETCH: Duration = Duration::from_millis(32);

/// The log line of a stretch of `whole` on core `core`, of which the LSM's own step took
/// `stepped` and telling the ranges what ended took the rest, with what the step `ran`. `None`
/// for a stretch shorter than [`LONG_STRETCH`].
#[must_use]
pub fn line(core: u16, whole: Duration, stepped: Duration, ran: StepRan) -> Option<Pending> {
    if whole < LONG_STRETCH {
        return None;
    }
    let attr = format!(
        "{{\"core\":{core},\"millis\":{},\"stepMillis\":{},\"bury\":{},\"flush\":{},\"job\":\"{}\",\"install\":{}}}",
        whole.as_millis(),
        stepped.as_millis(),
        ran.bury,
        ran.flush,
        ran.job.unwrap_or("none"),
        ran.install
    );
    // TeselaDB's own line: it has no identifier of the reference server.
    Some(Pending { id: 0, msg: "a long stretch of the LSM's background work".to_owned(), attr })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_short_stretch_is_not_said() {
        let ran = StepRan { flush: true, ..StepRan::default() };
        assert!(line(3, LONG_STRETCH - Duration::from_millis(1), Duration::ZERO, ran).is_none());
    }

    #[test]
    fn a_long_stretch_says_what_ran_and_where_its_time_went() {
        let ran = StepRan { bury: false, flush: false, job: Some("compact"), install: true };
        let whole = Duration::from_millis(240);
        let said = line(5, whole, Duration::from_millis(230), ran).expect("a long one");
        assert_eq!(said.msg, "a long stretch of the LSM's background work");
        assert_eq!(
            said.attr,
            r#"{"core":5,"millis":240,"stepMillis":230,"bury":false,"flush":false,"job":"compact","install":true}"#
        );
        let idle = line(0, LONG_STRETCH, LONG_STRETCH, StepRan::default()).expect("at the bound");
        assert!(idle.attr.contains(r#""job":"none""#), "{}", idle.attr);
    }
}
