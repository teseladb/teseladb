//! When the keys that a table or an index that is gone left in the ranges are freed: once nobody in the cluster can read
//! them.
//!
//! The transaction that drops them leaves a note. A note is acted on when the oldest snapshot of every session of every
//! node sees it, as whoever reads from there on finds the table as it is after the change. A physical backup and who reads
//! the history of the ranges are not sessions: what is freed is removed with a version of its own, so a read at a mark of
//! before finds what there was while the ranges keep their history, and is refused once they do not.

use teseladb_hlc::Hlc;
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_store::kv::ReadAt;
use teseladb_rel_store::maintenance::{self, notes};
use teseladb_rel_store::online::alone;
use teseladb_rel_txn::prepared;

use super::databases::place;
use super::{activity, peers};

/// The microseconds after which a prepared transaction that holds this back is told to the log: whoever prepared it may
/// have forgotten it, and the disk does not go down.
const FORGOTTEN: i64 = 3_600_000_000;
/// The milliseconds from the start of the clock to 2000-01-01 UTC, from which a prepared transaction counts its moment.
const EPOCH_MS: i64 = 946_684_800_000;

/// Says that a transaction prepared so many microseconds ago holds this back.
#[cold]
fn held_back(gid: &str, age: i64) -> SqlError {
    let message = format!("prepared transaction \"{gid}\" keeps what was dropped from being freed");
    SqlError::message(Severity::Warning, states::WARNING, message)
        .detail(format!("It was prepared {} minutes ago.", age / 60_000_000))
        .hint("Finish it with COMMIT PREPARED or ROLLBACK PREPARED.")
}

/// The last mark that no reader of the database of the session is behind of, which is not after `now`. `None` while one
/// takes its snapshot, or a transaction is prepared: it says when it was prepared, and not from when it reads.
/// One that was forgotten goes to `told`.
fn seen_by_all(s: &mut Session, now: Hlc, told: &mut Vec<SqlError>) -> SqlResult<Option<Hlc>> {
    // The sessions come first: one that prepares its transaction meanwhile is found among the prepared ones.
    let sessions = activity::all(&peers(s)?)?;
    let cluster = place(s)?.cluster;
    let mut waiting = prepared::list(&cluster)?;
    waiting.retain(|(_, p)| p.database == s.database.0);
    if !waiting.is_empty() {
        let time = (now.physical.cast_signed() - EPOCH_MS) * 1_000;
        let forgotten = waiting.iter().filter(|(_, p)| time - p.at >= FORGOTTEN);
        told.extend(forgotten.map(|(_, p)| held_back(&p.gid, time - p.at)));
        return Ok(None);
    }
    // Who begins from here on may have a clock that is behind.
    let physical = now.physical.saturating_sub(cluster.uncertain_ms());
    let readers = sessions.iter().filter(|a| a.database == s.database).filter_map(|a| a.reads_from);
    let oldest = readers.fold(Hlc { physical, ..now }, Ord::min);
    Ok((oldest != activity::TAKING).then_some(oldest))
}

/// Frees what is gone from the database of the session, and gives how many notes were acted on and what the log has to
/// know: the errors of those that could not be, and a prepared transaction that nobody ends. The background work of every
/// node calls it, outside any transaction. Each note is taken out in a transaction of its own that commits once its keys
/// are gone, so one that stops halfway leaves it for the next time, and of two nodes at once the second passes over it.
///
/// # Errors
///
/// A node that is there did not say what its sessions do, or the ranges do not answer: nothing was freed.
pub fn free(s: &mut Session) -> SqlResult<(usize, Vec<SqlError>)> {
    let database = s.database.0;
    let source = place(s)?.source;
    let found = alone(s, |s| {
        let (kv, at) = (source.kv(s)?, source.at(s)?);
        Ok((!notes(&kv, database, at)?.is_empty()).then_some(at.mark))
    })?;
    let Some(now) = found else { return Ok((0, Vec::new())) };
    let (mut count, mut errors) = (0, Vec::new());
    let Some(mark) = seen_by_all(s, now, &mut errors)? else { return Ok((0, errors)) };
    let seen = alone(s, |s| {
        let (kv, at) = (source.kv(s)?, source.at(s)?);
        notes(&kv, database, ReadAt { mark, ..at })
    });
    let seen = match seen {
        Ok(seen) => seen,
        // The oldest snapshot is of before what the ranges keep. Its transaction has to end first.
        Err(e) if e.code == states::T_R_SERIALIZATION_FAILURE => return Ok((0, Vec::new())),
        Err(e) => return Err(e),
    };
    for note in &seen {
        let freed = alone(s, |s| {
            let (kv, at) = (source.kv(s)?, source.at(s)?);
            maintenance::free(&kv, at, note)
        });
        match freed {
            Ok(freed) => count += usize::from(freed),
            Err(e) => errors.push(e),
        }
    }
    Ok((count, errors))
}
