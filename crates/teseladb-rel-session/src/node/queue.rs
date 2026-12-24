//! The queue of the notifications of a database (036 FR-007): rows of the cluster, one for each notification, at the place
//! it has in the queue. Who notifies writes first the head, which only one transaction at a time can hold: so the places
//! follow the order of the commits, as with the lock of the reference, and whoever reads up to a head misses nothing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_range::rows::LockMode;
use teseladb_rel_core::{Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_store::kv::{Expect, KvHandle, KvSource, KvWrite, ReadAt, See, WriteBatch};
use teseladb_rel_txn::client::{Client, Put, Waits, Wants, Written};
use teseladb_rel_txn::port::Cluster;

use super::leases::{Part, key, number};
use super::{Answer, Ask, Peers};
use crate::notify::{Bus, Notification};

/// The size of a page of the queue, in which its limit is counted.
const PAGE: u64 = 8192;
/// How many pages are written between two looks at what everyone read.
const CLEANUP: u64 = 4;
/// What a notification takes besides its texts.
const HEADER: u64 = 16;
/// How often a session is warned of a queue that fills up, in milliseconds.
const WARN_EVERY: u64 = 5_000;
/// How often the head is looked at though nobody told of anything, in milliseconds: a node may miss a message.
const LOOK_EVERY: u64 = 1_000;
/// The most rows of a request.
const ROWS: u32 = 500;

/// The notifications of a database for a session.
pub struct Queue {
    cluster: Rc<dyn Cluster>,
    peers: Rc<dyn Peers>,
    source: Rc<dyn KvSource>,
    root: Vec<u8>,
    database: Oid,
    backend: i32,
    channels: RefCell<Vec<String>>,
    /// Up to where it read, while it listens.
    at: Cell<u64>,
    looked: Cell<u64>,
    warned: Cell<u64>,
    /// The head the transaction in course leaves, and whether what everyone read has to go.
    written: Cell<Option<u64>>,
    cleans: Cell<bool>,
}

/// What the queue has of a notification.
fn encode(backend: i32, n: &Notification) -> Vec<u8> {
    let length = n.channel.len() as u8;
    let parts = [&backend.to_be_bytes()[..], &[length], n.channel.as_bytes(), n.payload.as_bytes()];
    parts.concat()
}

fn decode(bytes: &[u8]) -> Option<(i32, Notification)> {
    let (backend, rest) = bytes.split_first_chunk()?;
    let (length, rest) = rest.split_first()?;
    let (channel, payload) = rest.split_at_checked(usize::from(*length))?;
    let text = |b| std::str::from_utf8(b).ok().map(Rc::from);
    let n = Notification { channel: text(channel)?, payload: text(payload)? };
    Some((i32::from_be_bytes(*backend), n))
}

impl Queue {
    /// The queue of a database for the session of a backend, under the keys that start with `root`.
    pub fn new(
        cluster: Rc<dyn Cluster>,
        peers: Rc<dyn Peers>,
        source: Rc<dyn KvSource>,
        root: Vec<u8>,
        (database, backend): (Oid, i32),
    ) -> Queue {
        Queue {
            cluster,
            peers,
            source,
            root,
            database,
            backend,
            channels: RefCell::default(),
            at: Cell::default(),
            looked: Cell::default(),
            warned: Cell::default(),
            written: Cell::default(),
            cleans: Cell::default(),
        }
    }

    fn key(&self, part: Part, rest: &[u64]) -> Vec<u8> {
        key(&self.root, part, self.database, rest)
    }

    fn now(&self) -> u64 {
        self.cluster.now().physical
    }

    /// The last committed values between two keys, without the end.
    fn rows(&self, mut from: Vec<u8>, end: &[u8]) -> SqlResult<Vec<(Vec<u8>, Rc<[u8]>)>> {
        let mut out = Vec::new();
        loop {
            let mut client = Client::new(self.cluster.clone());
            let (rows, next) = client.latest((&from, end), ROWS, false)?;
            out.extend(rows.into_iter().map(|(key, value)| (key, Rc::from(&value.bytes[..]))));
            match next {
                Some(at) => from = at,
                None => return Ok(out),
            }
        }
    }

    /// A place of the queue that is committed: where it ends or where it begins.
    fn place(&self, part: Part) -> SqlResult<u64> {
        let key = self.key(part, &[]);
        let end = [&key[..], &[0]].concat();
        self.rows(key, &end)?.first().map_or(Ok(0), |(_, value)| number(value))
    }

    /// Takes the head for the transaction in course and moves it.
    fn advance(&self, kv: &KvHandle, by: u64) -> SqlResult<u64> {
        let key = self.key(Part::Head, &[]);
        let at = ReadAt { see: See::Latest, ..ReadAt::default() };
        loop {
            let now = kv.borrow_mut().get(&key, at)?;
            let head = now.as_ref().map_or(Ok(0), |v| number(&v.bytes))?;
            let expect = now.map_or(Expect::Absent, |v| Expect::Version(v.version));
            let mut batch = WriteBatch { at, ..WriteBatch::default() };
            batch.add(key.clone(), Some((head + by).to_be_bytes().to_vec()), expect);
            let written = kv.borrow_mut().write(batch)?;
            match written {
                KvWrite::Done(_) => return Ok(head),
                // Another transaction notified in between.
                KvWrite::Exists { .. } | KvWrite::Changed { .. } => {}
                KvWrite::Blocked { .. } => {
                    return Err(SqlError::internal("the queue of the notifications did not wait"));
                }
            }
        }
    }

    /// Who is listening from further back, with its place.
    fn last_reader(&self) -> SqlResult<Option<(u64, i32)>> {
        let answers = self.peers.ask(&Ask::Listening(self.database))?;
        let of = |answer| match answer {
            Answer::Listening(reader) => reader,
            _ => None,
        };
        Ok(answers.into_iter().filter_map(of).min())
    }

    /// Removes what everyone has read.
    fn clean(&self) -> SqlResult<()> {
        // The head is read before who listens: whoever comes later starts at it or after it.
        let head = self.place(Part::Head)?;
        let end = self.last_reader()?.map_or(head, |(at, _)| at.min(head));
        let tail = self.place(Part::Tail)?;
        if tail >= end {
            return Ok(());
        }
        let (from, to) = (self.key(Part::Notice, &[tail]), self.key(Part::Notice, &[end]));
        let old = self.rows(from, &to)?;
        let place = (self.key(Part::Tail, &[]), Some(end.to_be_bytes().to_vec()));
        let mut puts: Vec<_> = old.into_iter().map(|(key, _)| (key, None)).collect();
        puts.push(place);
        for part in puts.chunks(ROWS as usize) {
            let put = |(key, value): &(Vec<u8>, Option<Vec<u8>>)| Put {
                key: key.clone(),
                value: value.clone(),
                wants: Wants::Any,
                mode: LockMode::Update,
            };
            let part: Vec<Put> = part.iter().map(put).collect();
            let mut client = Client::new(self.cluster.clone());
            match client.write(&part, &[], Waits::default()) {
                Ok(Written::Done(_)) => client.commit(None, false)?,
                // Another session is doing the same.
                Ok(_) => return client.abort(),
                Err(e) => {
                    client.abort()?;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Warns of a queue that is more than half full.
    fn warn(&self, s: &mut Session, used: f64) -> SqlResult<()> {
        let now = self.now();
        if used < 0.5 || now < self.warned.get() + WARN_EVERY {
            return Ok(());
        }
        self.warned.set(now);
        let message = format!("NOTIFY queue is {:.0}% full", used * 100.0);
        let warning = SqlError::message(Severity::Warning, states::WARNING, message);
        let warning = match self.last_reader()? {
            None => warning,
            Some((_, backend)) => warning
                .detail(format!(
                    "The server process with PID {backend} is among those with the oldest transactions."
                ))
                .hint(
                    "The NOTIFY queue cannot be emptied until that process ends its current \
                     transaction.",
                ),
        };
        s.notice(warning);
        Ok(())
    }

    fn used(s: &Session, (tail, head): (u64, u64)) -> f64 {
        let pages = s.guc.int("max_notify_queue_pages", 1_048_576).max(1);
        (head / PAGE).saturating_sub(tail / PAGE) as f64 / pages as f64
    }
}

impl Bus for Queue {
    fn listen(&self, _: &mut Session, channel: &str) -> SqlResult<()> {
        if self.channels.borrow().is_empty() {
            // First that it listens, and then from where: nobody removes in between what it has to read.
            self.peers.hear(self.database, self.backend, Some(0));
            let head = self.place(Part::Head);
            match &head {
                Ok(head) => {
                    self.at.set(*head);
                    self.peers.hear(self.database, self.backend, Some(*head));
                }
                Err(_) => self.peers.hear(self.database, self.backend, None),
            }
            head?;
        }
        self.channels.borrow_mut().push(channel.to_owned());
        Ok(())
    }

    fn unlisten(&self, channel: &str) {
        let mut channels = self.channels.borrow_mut();
        channels.retain(|c| c != channel);
        if channels.is_empty() {
            self.peers.hear(self.database, self.backend, None);
        }
    }

    fn publish(&self, s: &mut Session, notifications: &[Notification]) -> SqlResult<()> {
        let length = |n: &Notification| {
            let texts = (n.channel.len() + n.payload.len() + 2) as u64;
            (HEADER + texts).next_multiple_of(4)
        };
        let total = notifications.iter().map(length).sum::<u64>();
        let kv = self.source.kv(s)?;
        let head = self.advance(&kv, total)?;
        let used = Queue::used(s, (self.place(Part::Tail)?, head));
        self.warn(s, used)?;
        if used >= 1.0 {
            let message = "too many notifications in the NOTIFY queue";
            return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
        }
        let mut place = head;
        for part in notifications.chunks(ROWS as usize) {
            let mut batch = WriteBatch::default();
            for n in part {
                batch.put(self.key(Part::Notice, &[place]), encode(self.backend, n));
                place += length(n);
            }
            let written = kv.borrow_mut().write(batch)?;
            if !matches!(written, KvWrite::Done(_)) {
                return Err(SqlError::internal("a notification was not written"));
            }
        }
        self.written.set(Some(place));
        let step = CLEANUP * PAGE;
        if head / step != place / step {
            self.cleans.set(true);
        }
        Ok(())
    }

    fn ended(&self, commit: bool) {
        let Some(head) = self.written.take().filter(|_| commit) else { return };
        self.peers.tell(&Ask::Notified(self.database, head));
        // What it could not remove stays for the next one that notifies.
        if self.cleans.get() && self.clean().is_ok() {
            self.cleans.set(false);
        }
    }

    fn take(&self) -> SqlResult<Vec<(i32, Notification)>> {
        let (at, now) = (self.at.get(), self.now());
        if self.channels.borrow().is_empty()
            || self.peers.notified(self.database) <= at && now < self.looked.get() + LOOK_EVERY
        {
            return Ok(Vec::new());
        }
        let head = self.place(Part::Head)?;
        self.looked.set(now);
        if head <= at {
            return Ok(Vec::new());
        }
        let (from, to) = (self.key(Part::Notice, &[at]), self.key(Part::Notice, &[head]));
        let wrong = || SqlError::internal("a notification that cannot be read");
        let rows = self.rows(from, &to)?.into_iter();
        let mut all = rows.map(|(_, value)| decode(&value).ok_or_else(wrong));
        let all = all.by_ref().collect::<SqlResult<Vec<_>>>()?;
        self.at.set(head);
        self.peers.hear(self.database, self.backend, Some(head));
        let channels = self.channels.borrow();
        Ok(all.into_iter().filter(|(_, n)| channels.iter().any(|c| **c == *n.channel)).collect())
    }

    fn usage(&self, s: &mut Session) -> SqlResult<f64> {
        self.clean()?;
        Ok(Queue::used(s, (self.place(Part::Tail)?, self.place(Part::Head)?)))
    }
}
