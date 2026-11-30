//! The mailboxes of an exchange on a core: the bounded queue a mailbox holds, the post that hands a frame to the
//! mailbox's core, and the inbox an operator reads its frames from.

use super::*;

/// Frames one mailbox may hold before its reader takes them.
pub const MAX_MAILBOX_FRAMES: usize = 65_536;

/// Bytes one mailbox may hold before its reader takes them (counted as the router counts waiting frames).
pub const MAX_MAILBOX_BYTES: usize = 256 << 20;

/// The frames of one mailbox, bounded: a reader that falls behind (or peers that send past their credit faster than it
/// reads) makes it overflow rather than grow without bound. Once it overflowed it takes no more frames, and its
/// reader ends its statement with [`mailbox_overflow`].
#[derive(Debug, Default)]
pub struct MailboxQueue {
    frames: VecDeque<(NodeId, SqlFrame)>,
    bytes: usize,
    overflowed: bool,
}

impl MailboxQueue {
    /// Takes `frame` from `from`; `false` when the queue is full (it overflowed, now or before) and drops it.
    pub fn push(&mut self, from: NodeId, frame: SqlFrame) -> bool {
        let size = held_size(&frame);
        if self.overflowed
            || self.frames.len() >= MAX_MAILBOX_FRAMES
            || self.bytes.saturating_add(size) > MAX_MAILBOX_BYTES
        {
            self.overflowed = true;
            return false;
        }
        self.bytes += size;
        self.frames.push_back((from, frame));
        true
    }

    /// The oldest frame.
    pub fn pop(&mut self) -> Option<(NodeId, SqlFrame)> {
        let (from, frame) = self.frames.pop_front()?;
        self.bytes = self.bytes.saturating_sub(held_size(&frame));
        Some((from, frame))
    }

    /// Whether a frame was dropped because the queue was full.
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// Frames and bytes it holds.
    pub fn held(&self) -> (usize, usize) {
        (self.frames.len(), self.bytes)
    }
}

/// The error a statement ends with when one of its mailboxes overflowed: its frames are no longer all there.
pub fn mailbox_overflow() -> teseladb_sqlplan::common::SqlError {
    teseladb_sqlexec::error::exceeded_memory_limit(format!(
        "a mailbox of the statement's exchange passed {MAX_MAILBOX_FRAMES} frames or {MAX_MAILBOX_BYTES} bytes"
    ))
}

#[derive(Default)]
struct Mailbox {
    frames: MailboxQueue,
    /// What the pieces of its fragment read away gave (025 FR-045), as they came.
    pieces: VecDeque<PieceOut>,
    waiter: Option<answer::Sender<()>>,
}

impl Mailbox {
    fn wake(&mut self) {
        if let Some(waiter) = self.waiter.take() {
            // A send fails only when the waiter is gone (its statement ended): nobody is left to wake.
            let _ = waiter.send(());
        }
    }
}

/// Where the thread that reads a piece of a fragment away (a fold thread or another reactor) sends what it reads:
/// the fragment's mailbox on its shard.
#[derive(Debug, Clone, Copy)]
pub struct PiecePost {
    shard: u32,
    mailbox: u64,
}

impl PiecePost {
    /// Sends `out` to the fragment, from any thread: `false` once no engine runs. A fragment that ended has no
    /// mailbox, and `out` is dropped on its shard.
    pub fn post(&self, out: PieceOut) -> bool {
        let mailbox = self.mailbox;
        wait::post(
            self.shard,
            Box::new(move || {
                MAILBOXES.with(|boxes| {
                    if let Some(mailbox) = boxes.borrow_mut().get_mut(&mailbox) {
                        mailbox.pieces.push_back(out);
                        mailbox.wake();
                    }
                });
            }),
        )
    }

    /// The shard of the fragment.
    pub fn shard(&self) -> u32 {
        self.shard
    }
}

thread_local! {
    static MAILBOXES: RefCell<HashMap<u64, Mailbox>> = RefCell::new(HashMap::new());
}

pub(super) fn post(shard: u32, mailbox: u64, from: NodeId, frame: SqlFrame) {
    // The rows cross between cores when the mailbox is on another shard than the thread that hands them.
    let crossing = if wait::this_shard() == Some(shard) { 0 } else { rows_len(&frame) };
    let posted = wait::post(
        shard,
        Box::new(move || {
            MAILBOXES.with(|boxes| {
                if let Some(mailbox) = boxes.borrow_mut().get_mut(&mailbox) {
                    if !mailbox.frames.push(from, frame) {
                        DROPPED.fetch_add(1, Ordering::Relaxed);
                    }
                    // Woken also on an overflow: its reader ends the statement.
                    mailbox.wake();
                }
            });
        }),
    );
    if posted {
        BYTES_CORES.fetch_add(crossing, Ordering::Relaxed);
    } else {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// The mailbox of a statement's endpoints on the shard of the engine thread that opened it. Dropped, its endpoints
/// read no more.
#[derive(Debug)]
pub struct Inbox {
    id: u64,
    shard: u32,
    endpoints: Vec<Endpoint>,
}

impl Inbox {
    /// A mailbox on the caller's shard.
    ///
    /// # Errors
    ///
    /// When the caller is not an engine thread.
    pub fn open() -> std::io::Result<Inbox> {
        let shard = wait::this_shard()
            .ok_or_else(|| std::io::Error::other("an SQL inbox opens in an engine thread"))?;
        let id = NEXT_MAILBOX.fetch_add(1, Ordering::Relaxed);
        MAILBOXES.with(|boxes| boxes.borrow_mut().insert(id, Mailbox::default()));
        Ok(Inbox { id, shard, endpoints: Vec::new() })
    }

    /// The frames for `endpoint` come here, those that waited for it first.
    pub fn listen(&mut self, endpoint: Endpoint) {
        self.endpoints.push(endpoint);
        let waited = router().register(endpoint, self.shard, self.id);
        MAILBOXES.with(|boxes| {
            if let Some(mailbox) = boxes.borrow_mut().get_mut(&self.id) {
                for (from, frame) in waited {
                    mailbox.frames.push(from, frame);
                }
            }
        });
    }

    /// The next frame, if one is here.
    pub fn try_recv(&self) -> Option<(NodeId, SqlFrame)> {
        MAILBOXES.with(|boxes| boxes.borrow_mut().get_mut(&self.id)?.frames.pop())
    }

    /// Whether the mailbox overflowed ([`MailboxQueue`]): its reader ends the statement with [`mailbox_overflow`].
    pub fn overflowed(&self) -> bool {
        MAILBOXES.with(|boxes| boxes.borrow().get(&self.id).is_some_and(|m| m.frames.overflowed()))
    }

    /// Where the pieces of this mailbox's fragment read away send what they read.
    pub fn piece_post(&self) -> PiecePost {
        PiecePost { shard: self.shard, mailbox: self.id }
    }

    /// What a piece read away gave next, if anything is here.
    pub fn try_piece(&self) -> Option<PieceOut> {
        MAILBOXES.with(|boxes| boxes.borrow_mut().get_mut(&self.id)?.pieces.pop_front())
    }

    fn has_pieces(&self) -> bool {
        MAILBOXES.with(|boxes| boxes.borrow().get(&self.id).is_some_and(|m| !m.pieces.is_empty()))
    }

    /// The next frame, waiting for it until `deadline` (the engine thread parks meanwhile). `None` also once a
    /// piece read away gave something ([`Inbox::try_piece`]), and once the mailbox overflowed ([`Inbox::overflowed`]).
    pub fn recv_until(&self, deadline: Instant) -> Option<(NodeId, SqlFrame)> {
        loop {
            if let Some(frame) = self.try_recv() {
                return Some(frame);
            }
            if self.has_pieces() || self.overflowed() {
                return None;
            }
            let (tx, rx) = answer::channel::<()>();
            MAILBOXES.with(|boxes| {
                if let Some(mailbox) = boxes.borrow_mut().get_mut(&self.id) {
                    mailbox.waiter = Some(tx);
                }
            });
            if rx.recv_deadline(deadline).is_err() {
                return self.try_recv();
            }
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        {
            let mut router = router();
            for endpoint in &self.endpoints {
                router.unregister(endpoint, self.shard, self.id);
            }
        }
        MAILBOXES.with(|boxes| boxes.borrow_mut().remove(&self.id));
    }
}
