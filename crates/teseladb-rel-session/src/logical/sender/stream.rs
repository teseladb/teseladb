//! The loop that gives the changes of a slot: `WalSndLoop` with `XLogSendLogical`.

use std::collections::VecDeque;

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_sqlwire::rel::message::Body;
use teseladb_sqlwire::rel::{out, tag};

use super::command::{Arg, Opt};
use super::status::{self, Sending, Stage};
use crate::channel::{self, Arrived};
use crate::dispatch::Flow;
use crate::encoding::Encoding;
use crate::guc;
use crate::logical::changes::Changes;
use crate::logical::functions::{check, within};
use crate::logical::node::shared;
use crate::logical::pgoutput::{Options, PgOutput};
use crate::logical::slots::{self, Slot};
use crate::logical::{Lsn, mark, position, proto};

/// `CopyBothResponse`.
const COPY_BOTH: u8 = b'W';
/// What goes inside `CopyData`: from here, changes, whether it is alive and the state of the server.
const DATA: u8 = b'w';
const ALIVE: u8 = b'k';
const STATUS: u8 = b's';
/// And from there, how far it is, the feedback of a server that follows this one, and a question for the state.
const REPLY: u8 = b'r';
const FEEDBACK: u8 = b'h';
const QUESTION: u8 = b'p';

const TIMEOUT_MS: i64 = 60_000;
/// How long is waited, at the least and at the most, before looking again for changes when there were none, in microseconds.
const PAUSE: (u64, u64) = (5_000, 500_000);
/// How often the client is told up to where there is nothing for it, and how often its answer is kept when there was
/// nothing, in microseconds.
const TELL: i64 = 1_000_000;
const KEEP: i64 = 10_000_000;
/// How many messages go before looking at what the client says.
const LOOK: usize = 256;
/// How often how late the client is is measured, in microseconds, and how many of these can wait.
const LAG: i64 = 1_000_000;
const MOST_LAGS: usize = 8_192;

struct Stream {
    slot: String,
    sent: Lsn,
    /// Up to where the client has it for good, and up to where the slot says so.
    flushed: Lsn,
    kept: Lsn,
    kept_at: i64,
    /// The end of the last transaction that was sent.
    last: Lsn,
    /// When the client spoke last, and when it was told something of no change.
    replied: i64,
    told: i64,
    /// Whether the client was asked to say something.
    waits: bool,
    done_sending: bool,
    done_receiving: bool,
    /// When each transaction was sent, for each of the three things that the client does with it.
    lags: [VecDeque<(Lsn, i64)>; 3],
    measured: i64,
}

/// What came of looking at the client.
type Look = SqlResult<Option<Flow>>;

/// Starts to give the changes of a slot, until the client does not want more.
pub(super) fn run(s: &mut Session, name: &str, from: Lsn, options: &[Opt]) -> SqlResult<Flow> {
    slots::check_decoding(s)?;
    let slot = slots::acquire(s, name, true)?;
    slots::holding(s, name, |s| {
        check(s, &slot)?;
        let plugin = plugin(&slot, options)?;
        let from = from.max(slot.confirmed);
        let channel = channel::of(s)?;
        channel.write(s, |out| out::copy_response(out, COPY_BOTH, 0, 0))?;
        channel.flush(s)?;
        let now = s.env().now();
        let mut stream = Stream {
            slot: name.to_owned(),
            sent: from,
            flushed: 0,
            kept: slot.confirmed,
            kept_at: now,
            last: 0,
            replied: now,
            told: 0,
            waits: false,
            done_sending: false,
            done_receiving: false,
            lags: Default::default(),
            measured: 0,
        };
        status::set(s, Some(Sending { stage: Stage::Catchup, sent: from, ..Sending::default() }));
        let flow = stream.send(s, &slot, plugin);
        status::set(s, Some(Sending::default()));
        flow
    })
}

fn plugin(slot: &Slot, options: &[Opt]) -> SqlResult<PgOutput> {
    let value = |arg: &Arg| match arg {
        Arg::Text(text) => text.clone(),
        _ => String::new(),
    };
    let options: Vec<_> = options.iter().map(|(name, arg)| (name.clone(), value(arg))).collect();
    let options = Options::parse(&options).map_err(|e| within(slot, "startup", e))?;
    Ok(PgOutput::new(options, Encoding::default()))
}

fn gone() -> SqlError {
    let text = "unexpected EOF on standby connection";
    SqlError::message(Severity::Fatal, states::PROTOCOL_VIOLATION, text)
}

impl Stream {
    fn send(&mut self, s: &mut Session, slot: &Slot, mut plugin: PgOutput) -> SqlResult<Flow> {
        let mut changes = Changes::new(mark(self.sent.saturating_sub(1)));
        let mut pause = PAUSE.0;
        let channel = channel::of(s)?;
        loop {
            s.check()?;
            guc::reload(s)?;
            if let Some(flow) = self.listen(s)? {
                return Ok(flow);
            }
            if self.done_receiving && self.done_sending {
                break;
            }
            let end = shared(s)?.cluster.now();
            let commits = if changes.upto < end && !self.done_sending {
                changes.next(s, end, &mut plugin)?
            } else {
                Vec::new()
            };
            let is_idle = commits.is_empty();
            for commit in commits {
                let mut messages = Vec::new();
                plugin
                    .transaction(changes.past()?, &commit, &mut |at, _, text| {
                        messages.push((at, text));
                        Ok(())
                    })
                    .map_err(|e| within(slot, "change", e))?;
                if messages.is_empty() {
                    continue;
                }
                if let Some(flow) = self.give(s, &messages)? {
                    return Ok(flow);
                }
                self.last = commit.position() + 1;
                self.sent = self.sent.max(self.last);
                self.measure(s.env().now());
            }
            self.sent = self.sent.max(position(changes.upto) + 1);
            let sent = self.sent;
            status::change(s, |now| {
                now.sent = sent;
                now.stage = if is_idle { Stage::Streaming } else { now.stage };
            });
            if let Some(flow) = self.stay_alive(s)? {
                return Ok(flow);
            }
            channel.flush(s)?;
            if !is_idle {
                pause = PAUSE.0;
                continue;
            }
            channel.port().sleep(pause);
            pause = (pause * 2).min(PAUSE.1);
        }
        self.keep(s, true)?;
        // How the copy ends; the command ends after it.
        channel.write(s, |out| out::command_complete(out, "COPY 0"))?;
        Ok(Flow::Next)
    }

    /// Sends the messages of a transaction. What only tells how a table is has no position, and neither has what is not the
    /// last of what goes with it.
    fn give(&mut self, s: &mut Session, messages: &[(Lsn, Vec<u8>)]) -> Look {
        let channel = channel::of(s)?;
        let kind = |i: usize| messages.get(i).and_then(|(_, text)| text.first().copied());
        for (i, (at, text)) in messages.iter().enumerate() {
            let is_part = match kind(i) {
                Some(proto::tag::RELATION | proto::tag::TYPE) => true,
                Some(proto::tag::BEGIN) => kind(i + 1) == Some(proto::tag::ORIGIN),
                _ => false,
            };
            let at = if is_part { 0 } else { *at };
            let now = s.env().now();
            let head = [&at.to_be_bytes()[..], &at.to_be_bytes(), &now.to_be_bytes()].concat();
            channel.write(s, |out| out::copy_data(out, &[&[DATA], &head[..], text].concat()))?;
            if i % LOOK == LOOK - 1 {
                s.check()?;
                if let Some(flow) = self.listen(s)? {
                    return Ok(Some(flow));
                }
                if let Some(flow) = self.stay_alive(s)? {
                    return Ok(Some(flow));
                }
            }
        }
        Ok(None)
    }

    /// `ProcessRepliesIfAny`.
    fn listen(&mut self, s: &mut Session) -> Look {
        let channel = channel::of(s)?;
        while !self.done_receiving {
            let message = match channel.port().arrived()? {
                Arrived::Nothing => break,
                Arrived::Gone => return Err(gone()),
                Arrived::Message(message) => message,
            };
            match message.tag {
                tag::COPY_DATA => self.hear(s, &message.body)?,
                tag::COPY_DONE => {
                    if !self.done_sending {
                        channel.write(s, out::copy_done)?;
                        self.done_sending = true;
                    }
                    self.done_receiving = true;
                }
                tag::TERMINATE => {
                    self.keep(s, true)?;
                    return Ok(Some(Flow::End));
                }
                other => {
                    let text = format!("invalid standby message type \"{}\"", char::from(other));
                    let code = states::PROTOCOL_VIOLATION;
                    return Err(SqlError::message(Severity::Fatal, code, text));
                }
            }
            (self.replied, self.waits) = (s.env().now(), false);
        }
        self.keep(s, false)?;
        Ok(None)
    }

    /// `ProcessStandbyMessage`.
    fn hear(&mut self, s: &mut Session, body: &[u8]) -> SqlResult<()> {
        let mut body = Body::new(body);
        match body.byte()? {
            REPLY => {
                let at = [body.i64()?, body.i64()?, body.i64()?].map(i64::cast_unsigned);
                let time = body.i64()?;
                if body.byte()? != 0 {
                    self.tell(s, false)?;
                }
                let now = s.env().now();
                let lags = [0, 1, 2].map(|i| self.lag(i, at[i], now));
                let is_done = at.iter().all(|at| *at == self.sent);
                status::change(s, |sending| {
                    (sending.at, sending.replied) = (at, time);
                    for (old, new) in sending.lags.iter_mut().zip(lags) {
                        if new.is_some() || is_done {
                            *old = new;
                        }
                    }
                });
                self.flushed = self.flushed.max(at[1]);
                Ok(())
            }
            // Nothing of what is read is taken away before its time.
            FEEDBACK => Ok(()),
            QUESTION => {
                let end = position(shared(s)?.cluster.now());
                let next = shared(s)?.cluster.next_xid()?;
                let numbers = [end, next, next, s.env().now().cast_unsigned()];
                let body: Vec<u8> = numbers.iter().flat_map(|n| n.to_be_bytes()).collect();
                let channel = channel::of(s)?;
                channel.write(s, |out| out::copy_data(out, &[&[STATUS], &body[..]].concat()))
            }
            other => {
                let text = format!("unexpected message type \"{}\"", char::from(other));
                Err(SqlError::message(Severity::Fatal, states::PROTOCOL_VIOLATION, text))
            }
        }
    }

    /// Writes how far the client is. When it was given nothing meanwhile it can wait: nothing would be given again.
    fn keep(&mut self, s: &mut Session, at_once: bool) -> SqlResult<()> {
        if self.flushed <= self.kept {
            return Ok(());
        }
        let now = s.env().now();
        let matters = self.last > self.kept && self.last <= self.flushed;
        if at_once || matters || now >= self.kept_at + KEEP {
            slots::confirm(s, &self.slot, self.flushed, self.flushed)?;
            (self.kept, self.kept_at) = (self.flushed, now);
        }
        Ok(())
    }

    /// `WalSndKeepalive`.
    fn tell(&mut self, s: &mut Session, asks: bool) -> SqlResult<()> {
        let now = s.env().now();
        let head = [&self.sent.to_be_bytes()[..], &now.to_be_bytes()].concat();
        let message = [&[ALIVE], &head[..], &[u8::from(asks)]].concat();
        channel::of(s)?.write(s, |out| out::copy_data(out, &message))?;
        self.told = now;
        self.waits |= asks;
        Ok(())
    }

    /// Ends if the client says nothing for too long, and asks it before.
    fn stay_alive(&mut self, s: &mut Session) -> Look {
        let (now, timeout) = (s.env().now(), s.guc.int("wal_sender_timeout", TIMEOUT_MS) * 1_000);
        if timeout > 0 && now >= self.replied + timeout {
            let text = "terminating walsender process due to replication timeout";
            let code = states::SUCCESSFUL_COMPLETION;
            channel::of(s)?.port().log(&SqlError::message(Severity::Log, code, text));
            return Ok(Some(Flow::End));
        }
        if self.done_sending || self.waits {
            return Ok(None);
        }
        if timeout > 0 && now >= self.replied + timeout / 2 {
            self.tell(s, true)?;
        } else if self.flushed < self.sent && now >= self.told + TELL {
            self.tell(s, false)?;
        }
        Ok(None)
    }

    /// `LagTrackerWrite`.
    fn measure(&mut self, now: i64) {
        if now < self.measured + LAG {
            return;
        }
        self.measured = now;
        for sent in &mut self.lags {
            if sent.len() < MOST_LAGS {
                sent.push_back((self.last, now));
            }
        }
    }

    /// `LagTrackerRead`: how long the client took to do something with the last transaction that it did it with.
    fn lag(&mut self, which: usize, at: Lsn, now: i64) -> Option<i64> {
        let sent = &mut self.lags[which];
        let mut last = None;
        while sent.front().is_some_and(|(position, _)| *position <= at) {
            last = sent.pop_front();
        }
        last.map(|(_, when)| (now - when).max(0))
    }
}
