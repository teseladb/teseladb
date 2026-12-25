//! The stream of changes that comes of a publisher, and what it is told of how far this side is (see NOTICE).

use std::time::Duration;

use teseladb_rel_catalog::forms::PgSubscription;
use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::remote::{Answer, Copied, Network};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_sqlwire::rel::client::error_text;
use teseladb_sqlwire::rel::message::Body;

use super::{Step, Worker, log};
use crate::logical::subscription::publisher::{Gave, Publisher, quoted};
use crate::logical::workers::Work;
use crate::logical::{Lsn, shown};
use crate::node::{State, activity};
use crate::{dispatch, guc, stat};

/// How long it waits with nothing to do.
const NAP: Duration = Duration::from_secs(1);
const MILLI: i64 = 1_000;
const SECOND: i64 = 1_000_000;

/// The versions from which a publisher takes something.
const BINARY: i32 = 140_000;
const TWO_PHASE: i32 = 150_000;
const ORIGIN: i32 = 160_000;

/// The messages of the stream.
const DATA: u8 = b'w';
const KEEPALIVE: u8 = b'k';
const STATUS: u8 = b'r';

/// What was last told.
#[derive(Default)]
pub(super) struct Feedback {
    at: Lsn,
    time: i64,
}

fn lost(why: &str) -> SqlError {
    let text = format!("could not receive data from WAL stream: {why}");
    SqlError::new(states::PROTOCOL_VIOLATION, text)
}

/// The version of the protocol to ask of a server.
fn protocol(version: i32) -> u32 {
    match version {
        160_000.. => 4,
        150_000.. => 3,
        140_000.. => 2,
        _ => 1,
    }
}

/// Some names as one value: `stringlist_to_identifierstr`.
fn identifiers(names: &[String]) -> String {
    names.iter().map(|name| quoted(name)).collect::<Vec<_>>().join(",")
}

impl Publisher {
    /// Fails unless the other server says who it is: `walrcv_identify_system`.
    pub(super) fn identify(&mut self, s: &mut Session) -> SqlResult<()> {
        let failed =
            "could not receive database system identifier and timeline ID from the primary server";
        let rows = self.run(s, "IDENTIFY_SYSTEM")?.rows(states::PROTOCOL_VIOLATION, failed)?;
        let fields = rows.first().map_or(0, Vec::len);
        if rows.len() == 1 && fields >= 3 {
            return Ok(());
        }
        let text = "invalid response from primary server";
        Err(SqlError::new(states::PROTOCOL_VIOLATION, text).detail(format!(
            "Could not identify system: got {} rows and {fields} fields, expected 1 rows and 3 or more fields.",
            rows.len()
        )))
    }

    /// Has the changes of a slot come: `walrcv_startstreaming`.
    pub(super) fn start(
        &mut self,
        s: &mut Session,
        slot: &str,
        from: Lsn,
        of: &PgSubscription,
        two_phase: bool,
    ) -> SqlResult<()> {
        let version = self.link.version();
        let mut options = vec![format!("proto_version '{}'", protocol(version))];
        options.extend((two_phase && version >= TWO_PHASE).then(|| "two_phase 'on'".to_owned()));
        if let Some(origin) = of.suborigin.as_ref().filter(|_| version >= ORIGIN) {
            options.push(format!("origin {}", quote_literal(origin)));
        }
        let names = identifiers(&of.subpublications);
        options.push(format!("publication_names {}", quote_literal(&names)));
        options.extend((of.subbinary && version >= BINARY).then(|| "binary 'true'".to_owned()));
        let command = format!(
            "START_REPLICATION SLOT {} LOGICAL {} ({})",
            quoted(slot),
            shown(from),
            options.join(", ")
        );
        match self.run(s, &command)? {
            Gave::CopyBoth | Gave::Done => Ok(()),
            other => {
                let why = if let Gave::Failed(_, why) = other { why } else { String::new() };
                let text = format!("could not start WAL streaming: {why}");
                Err(SqlError::new(states::PROTOCOL_VIOLATION, text))
            }
        }
    }

    /// What came of the stream: `None` when nothing did yet, and nothing inside at its end.
    pub(super) fn receive(
        &mut self,
        s: &mut Session,
        wait: bool,
    ) -> SqlResult<Option<Option<Vec<u8>>>> {
        match self.link.get_copy(s, wait)? {
            Copied::Nothing => return Ok(None),
            Copied::Data(data) => return Ok(Some(Some(data))),
            Copied::Done => self.ended = true,
        }
        match self.link.next(s)? {
            Some(Answer::Error(e)) => Err(lost(&error_text(&e))),
            Some(Answer::Command(_)) => match self.link.next(s)? {
                Some(Answer::Error(e)) if self.link.is_open() => {
                    let text =
                        format!("unexpected result after CommandComplete: {}", error_text(&e));
                    Err(SqlError::new(states::PROTOCOL_VIOLATION, text))
                }
                _ => Ok(Some(None)),
            },
            None | Some(Answer::CopyIn(_)) => Ok(Some(None)),
            Some(_) => Err(lost("")),
        }
    }

    /// Ends the stream, which the other side may have ended before: `walrcv_endstreaming`.
    pub(super) fn end(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.link.end_copy(s, None).is_err() {
            return Ok(());
        }
        // What the other side had already sent is not applied.
        while !self.ended && !matches!(self.link.get_copy(s, true)?, Copied::Done) {}
        while let Some(answer) = self.link.next(s)? {
            if let Answer::Error(e) = answer {
                let text = format!("error reading result of streaming command: {}", error_text(&e));
                return Err(SqlError::new(states::PROTOCOL_VIOLATION, text));
            }
        }
        self.log_notices(s);
        Ok(())
    }
}

impl Worker {
    /// Applies what comes until the stream ends: `LogicalRepApplyLoop`.
    pub(super) fn follow(
        &mut self,
        s: &mut Session,
        link: &mut Publisher,
        mut last: Lsn,
    ) -> Step<()> {
        let network = Network::of(s)?;
        let (mut heard, mut pinged) = (s.env().now(), false);
        activity::report(s, State::Idle, None);
        loop {
            s.check()?;
            let mut ends = false;
            while let Some(came) = link.receive(s, false)? {
                s.check()?;
                let Some(bytes) = came else {
                    log(s, "data stream from publisher has ended");
                    ends = true;
                    break;
                };
                guc::reload(s)?;
                (heard, pinged) = (s.env().now(), false);
                self.hears(s, link, &bytes, &mut last)?;
            }
            if !ends {
                self.tell(s, link, last, false, false)?;
            }
            if !self.in_transaction {
                self.reread_alone(s)?;
                self.process(s, link, last)?;
            }
            if ends {
                break;
            }
            guc::reload(s)?;
            if network.wait(s, &mut [&mut *link.link], Some(NAP))?.is_some() {
                continue;
            }
            let limit = s.guc.int("wal_receiver_timeout", 60_000) * MILLI;
            let silence = s.env().now() - heard;
            if limit > 0 && silence >= limit {
                let text = "terminating logical replication worker due to timeout";
                return Err(SqlError::new(states::CONNECTION_FAILURE, text).into());
            }
            let asks = limit > 0 && !pinged && silence >= limit / 2;
            pinged |= asks;
            self.tell(s, link, last, asks, asks)?;
            if !dispatch::is_started(s) {
                stat::flush(s);
            }
        }
        link.end(s)?;
        Ok(())
    }

    /// Does what a message of the stream says.
    fn hears(
        &mut self,
        s: &mut Session,
        link: &mut Publisher,
        bytes: &[u8],
        last: &mut Lsn,
    ) -> Step<()> {
        let mut body = Body::new(bytes);
        match body.byte()? {
            DATA => {
                let start = body.i64()?.cast_unsigned();
                let end = body.i64()?.cast_unsigned();
                let time = body.i64()?;
                *last = (*last).max(start).max(end);
                notes(s, *last, time, false);
                self.dispatch(s, link, body.rest())?;
            }
            KEEPALIVE => {
                let end = body.i64()?.cast_unsigned();
                let time = body.i64()?;
                let wants = body.byte()? != 0;
                *last = (*last).max(end);
                self.tell(s, link, *last, wants, false)?;
                notes(s, *last, time, true);
            }
            // The others are of what is not asked for.
            _ => {}
        }
        Ok(())
    }

    /// Tells the publisher how far this side is, which it only does with something new or from time to time:
    /// `send_feedback`.
    fn tell(
        &mut self,
        s: &mut Session,
        link: &mut Publisher,
        at: Lsn,
        force: bool,
        asks: bool,
    ) -> SqlResult<()> {
        let interval = s.guc.int("wal_receiver_status_interval", 10) * SECOND;
        if !force && interval <= 0 {
            return Ok(());
        }
        let (now, at) = (s.env().now(), at.max(self.feedback.at));
        if !force && at == self.feedback.at && now - self.feedback.time < interval {
            return Ok(());
        }
        self.feedback = Feedback { at, time: now };
        let mut out = vec![STATUS];
        for number in [at, at, at, now.cast_unsigned()] {
            out.extend_from_slice(&number.to_be_bytes());
        }
        out.push(u8::from(asks));
        link.link.put_copy(s, &out)
    }

    /// Does what the tables that are being copied need, now that this side is at a place: `ProcessSyncingRelations`.
    pub(super) fn process(&mut self, s: &mut Session, link: &mut Publisher, at: Lsn) -> Step<()> {
        match self.work {
            Work::Table(table) => self.ends_copy(s, link, table, at),
            Work::Apply => {
                self.starts_copies(s, at)?;
                Ok(self.starts_sequences(s)?)
            }
            Work::Sequences => {
                let text = "sequence synchronization worker is not expected to process relations";
                Err(SqlError::internal(text).into())
            }
        }
    }
}

/// Leaves for the others how far the worker is: `UpdateWorkerStats`.
fn notes(s: &mut Session, last: Lsn, sent: i64, is_reply: bool) {
    let now = s.env().now();
    activity::note(s, |a| {
        let Some(of) = &mut a.applying else { return };
        (of.last, of.sent, of.received) = (last, sent, now);
        if is_reply {
            (of.reply, of.replied) = (last, sent);
        }
    });
}
