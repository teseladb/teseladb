//! The parts of a scattered aggregation: how much each asks of its core, whether its core folds it, driving the
//! parts sent away until each answers, and the partial groups of an answer.

use super::*;

/// The documents of the part a core is asked for, of a span with `left` documents under its cap
/// or of a range without one. A span of an index scan's keys goes in one part when its cap
/// fits in one: its core answers once, and leaves no part for the background's queue (010
/// FR-034).
pub(super) fn core_part(left: Option<usize>) -> u32 {
    let part = part_under_cap(left, if left.is_some() { SPAN_PART } else { SCATTER_PART });
    u32::try_from(part).unwrap_or(u32::MAX)
}

/// What the core of range `group`, which this node leads, is asked: to fold the span from
/// `start` to `end` with the program, at most `left` documents of it, going on with the
/// range's parts itself and answering once (010 FR-034); at the mark `at` when its command took
/// one for all its ranges (005 FR-044).
pub(super) fn folds_on_core(
    group: teseladb_types::GroupId,
    (start, end): (Vec<u8>, Vec<u8>),
    (program, left): (Arc<Program>, Option<usize>),
    (concern, at): (ReadConcern, Option<teseladb_hlc::Hlc>),
) -> DataReq {
    let scan = RemoteReq::Scan { start, end, limit: core_part(left), concern, backward: false };
    match at {
        Some(at) => DataReq::FoldsAt(group, scan, Fold(program, left), at),
        None => DataReq::Folds(group, scan, Fold(program, left)),
    }
}

/// How long the coordinator waits for the oldest part in flight before it looks at the others
/// (010 FR-034).
const POLL: Duration = Duration::from_millis(1);

/// Drives the parts of several ranges to their ends (010 FR-034), handling each range's answer as
/// it comes: sends the `first` part of every range, then each
/// range's next part as soon as its answer is back, without waiting for the other ranges. The
/// oldest part in flight is waited for up to [`POLL`]; at each wake every part already back goes
/// on. `answer` takes a range's index, its part and the answer, and gives the range's next part,
/// none when the range ended, or `None` to give up. `None` when `send` or `answer` gives up, a
/// part's sender goes away or `until` passes.
pub(super) fn drive<P, R: Send + 'static>(
    first: Vec<P>,
    until: Instant,
    mut send: impl FnMut(&P) -> Option<mpsc::Receiver<R>>,
    mut answer: impl FnMut(usize, P, R) -> Option<Option<P>>,
) -> Option<()> {
    let mut flying: VecDeque<(usize, P, mpsc::Receiver<R>)> = VecDeque::with_capacity(first.len());
    for (i, p) in first.into_iter().enumerate() {
        let rx = send(&p)?;
        flying.push_back((i, p, rx));
    }
    while let Some((_, _, oldest)) = flying.front() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let mut back = Vec::new();
        match oldest.recv_timeout(left.min(POLL)) {
            Ok(r) => back.push((0, r)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
        for (at, (_, _, rx)) in flying.iter().enumerate().skip(1) {
            match rx.try_recv() {
                Ok(r) => back.push((at, r)),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => return None,
            }
        }
        // From the last answered position down, so that the positions before stay where they are.
        let mut taken: Vec<(usize, P, R)> = Vec::with_capacity(back.len());
        for (at, r) in back.into_iter().rev() {
            let (i, p, _) = flying.remove(at).expect("an answered part in flight");
            taken.push((i, p, r));
        }
        for (i, p, r) in taken.into_iter().rev() {
            if let Some(next) = answer(i, p, r)? {
                let rx = send(&next)?;
                flying.push_back((i, next, rx));
            }
        }
    }
    Some(())
}

/// Whether this node publishes a view of the range of `p`, which only the range's leader does.
pub(super) fn leads_here(views: &[RangeViews], p: &Part) -> bool {
    views.get(usize::from(p.core)).is_some_and(|v| v.get(p.group).is_some())
}

/// The partial groups of a part in key order (several when this node's core went on with the
/// range's parts itself), the documents it read and where its range goes on, from the answer of
/// this node's core or of the leader on another node; `None` when either declined or the groups
/// do not read.
pub(super) fn groups_of(reply: DataReply) -> Option<(Vec<PartialGroups>, usize, Option<Vec<u8>>)> {
    let owned = |a: Arc<PartialGroups>| Arc::try_unwrap(a).unwrap_or_else(|a| (*a).clone());
    match reply {
        DataReply::Partial(Folded { before, groups, examined, next, left: false }) => {
            let mut all: Vec<PartialGroups> = before.into_iter().map(owned).collect();
            all.push(owned(groups?));
            Some((all, examined, next))
        }
        DataReply::Remote(RemoteReply::Pushed(Worked::Folded { groups, examined, next })) => {
            let examined = usize::try_from(examined).ok()?;
            Some((vec![PartialGroups::decode(&groups)?], examined, next))
        }
        _ => None,
    }
}
