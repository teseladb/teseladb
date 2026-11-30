//! The memory of a SQL statement, counted by what its buffers reserve (025 FR-034).
//!
//! A statement has one [`MemoryAccount`] in each shard it runs on. While a step of the statement runs, its account
//! is the thread's current one ([`MemoryAccount::enter`]); every buffer reserved then is charged to it and gives its
//! bytes back when it is freed, wherever that happens on the thread. The account belongs to the shard's SQL share
//! ([`SqlShare`]), which reserves nothing at rest and grows up to its ceiling, a quarter of the core's memory, as the
//! statements of the shard reserve.
//!
//! An operator keeps a [`Reservation`] with what it holds: past its limit (`sqlStatementMemoryLimitBytes`) it spills,
//! and when it cannot spill it fails with `ExceededMemoryLimit`. The statement as a whole fails with the same code when
//! its account passes the node's limit per operation (`internalQueryMaxMemoryUsageBytesPerOperation`).

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

/// The code of `ExceededMemoryLimit`.
pub const EXCEEDED_MEMORY_LIMIT: i32 = 146;

/// Why memory could not be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    /// An operator would hold more than its limit: it spills, or fails with 146 if it cannot.
    OperatorLimit {
        /// The bytes the operator would hold.
        requested: usize,
        /// Its limit.
        limit: usize,
    },
    /// The statement passed the node's limit per operation in this shard.
    StatementLimit {
        /// The bytes the statement holds in the shard.
        used: usize,
        /// The node's limit per operation.
        limit: usize,
    },
    /// The shard's SQL share reached its ceiling: the operators spill what they can.
    ShareCeiling {
        /// The bytes of all the statements of the shard.
        used: usize,
        /// The ceiling of the share.
        ceiling: usize,
    },
}

impl MemoryError {
    /// The code the statement fails with when this error ends it.
    pub fn code(&self) -> i32 {
        EXCEEDED_MEMORY_LIMIT
    }

    /// Whether spilling is the answer: an operator over its own limit or a share at its ceiling.
    pub fn asks_to_spill(&self) -> bool {
        !matches!(self, Self::StatementLimit { .. })
    }
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OperatorLimit { requested, limit } => {
                write!(
                    f,
                    "an operator would hold {requested} bytes, over its limit of {limit} bytes"
                )
            }
            Self::StatementLimit { used, limit } => {
                write!(
                    f,
                    "the statement holds {used} bytes, over the limit of {limit} bytes per operation"
                )
            }
            Self::ShareCeiling { used, ceiling } => {
                write!(
                    f,
                    "the statements of the shard hold {used} bytes, at the ceiling of {ceiling} bytes"
                )
            }
        }
    }
}

impl std::error::Error for MemoryError {}

#[derive(Debug)]
struct ShareInner {
    used: Cell<usize>,
    peak: Cell<usize>,
    ceiling: usize,
}

/// The part of a shard's memory the SQL statements take: nothing at rest, at most its ceiling.
#[derive(Debug, Clone)]
pub struct SqlShare(Rc<ShareInner>);

impl SqlShare {
    /// A share that can grow up to `ceiling` bytes.
    pub fn new(ceiling: usize) -> Self {
        Self(Rc::new(ShareInner { used: Cell::new(0), peak: Cell::new(0), ceiling }))
    }

    /// The bytes the statements of the shard hold.
    pub fn used(&self) -> usize {
        self.0.used.get()
    }

    /// The most the statements of the shard held at once.
    pub fn peak(&self) -> usize {
        self.0.peak.get()
    }

    /// The ceiling of the share.
    pub fn ceiling(&self) -> usize {
        self.0.ceiling
    }

    /// Whether the share reached its ceiling.
    pub fn is_full(&self) -> bool {
        self.used() >= self.0.ceiling
    }

    fn add(&self, bytes: usize) {
        let used = self.0.used.get() + bytes;
        self.0.used.set(used);
        if used > self.0.peak.get() {
            self.0.peak.set(used);
        }
    }

    fn sub(&self, bytes: usize) {
        self.0.used.set(self.0.used.get().saturating_sub(bytes));
    }
}

#[derive(Debug)]
struct AccountInner {
    used: Cell<usize>,
    peak: Cell<usize>,
    limit: usize,
    share: Option<SqlShare>,
}

/// What one statement holds in one shard.
#[derive(Debug, Clone)]
pub struct MemoryAccount(Rc<AccountInner>);

thread_local! {
    static CURRENT: RefCell<Option<MemoryAccount>> = const { RefCell::new(None) };
}

impl MemoryAccount {
    /// An account whose statement fails past `limit` bytes, outside any share.
    pub fn new(limit: usize) -> Self {
        Self(Rc::new(AccountInner { used: Cell::new(0), peak: Cell::new(0), limit, share: None }))
    }

    /// An account whose statement fails past `limit` bytes, in the shard's `share`.
    pub fn in_share(limit: usize, share: SqlShare) -> Self {
        Self(Rc::new(AccountInner {
            used: Cell::new(0),
            peak: Cell::new(0),
            limit,
            share: Some(share),
        }))
    }

    /// The bytes the statement holds.
    pub fn used(&self) -> usize {
        self.0.used.get()
    }

    /// The most the statement held at once.
    pub fn peak(&self) -> usize {
        self.0.peak.get()
    }

    /// The node's limit per operation.
    pub fn limit(&self) -> usize {
        self.0.limit
    }

    /// The share of the shard, if the account is in one.
    pub fn share(&self) -> Option<&SqlShare> {
        self.0.share.as_ref()
    }

    /// Whether the statement is within its limit and the share below its ceiling: the error says which is not.
    pub fn check(&self) -> Result<(), MemoryError> {
        if self.used() > self.0.limit {
            return Err(MemoryError::StatementLimit { used: self.used(), limit: self.0.limit });
        }
        match &self.0.share {
            Some(share) if share.is_full() => {
                Err(MemoryError::ShareCeiling { used: share.used(), ceiling: share.ceiling() })
            }
            _ => Ok(()),
        }
    }

    /// Makes this account the thread's current one until the guard drops: the buffers reserved meanwhile are
    /// charged to it.
    pub fn enter(&self) -> Entered {
        let previous = CURRENT.with(|current| current.replace(Some(self.clone())));
        Entered { previous }
    }

    /// The account the thread charges now, if any.
    pub fn current() -> Option<MemoryAccount> {
        CURRENT.with(|current| current.borrow().clone())
    }

    /// Charges `bytes` to the account directly, as a buffer reserved while it is current does.
    pub fn add(&self, bytes: usize) {
        let used = self.0.used.get() + bytes;
        self.0.used.set(used);
        if used > self.0.peak.get() {
            self.0.peak.set(used);
        }
        if let Some(share) = &self.0.share {
            share.add(bytes);
        }
    }

    /// Gives `bytes` back to the account.
    pub fn sub(&self, bytes: usize) {
        self.0.used.set(self.0.used.get().saturating_sub(bytes));
        if let Some(share) = &self.0.share {
            share.sub(bytes);
        }
    }
}

/// The guard of [`MemoryAccount::enter`]: it gives the thread back its previous account.
#[derive(Debug)]
pub struct Entered {
    previous: Option<MemoryAccount>,
}

impl Drop for Entered {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// The bytes one buffer charged to the account that was current when it was reserved. It gives them back when it
/// drops, so a buffer freed later or by another operator of the statement still returns its bytes to its account.
#[derive(Debug, Default)]
pub struct Charge {
    account: Option<MemoryAccount>,
    bytes: usize,
}

impl Charge {
    /// Charges `bytes` to the thread's current account, if there is one.
    #[inline]
    pub fn current(bytes: usize) -> Self {
        if bytes == 0 {
            return Self::default();
        }
        match CURRENT.with(|current| current.borrow().clone()) {
            Some(account) => {
                account.add(bytes);
                Self { account: Some(account), bytes }
            }
            None => Self::default(),
        }
    }

    /// The buffer now holds `bytes`: the difference goes to or comes from its account. A buffer reserved with no
    /// account current takes the current one when it grows.
    #[inline]
    pub fn resize(&mut self, bytes: usize) {
        match &self.account {
            Some(account) => {
                if bytes > self.bytes {
                    account.add(bytes - self.bytes);
                } else {
                    account.sub(self.bytes - bytes);
                }
                self.bytes = bytes;
            }
            None => *self = Self::current(bytes),
        }
    }

    /// The bytes charged.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        if let Some(account) = &self.account {
            account.sub(self.bytes);
        }
    }
}

/// What one operator holds, against its limit.
#[derive(Debug, Clone)]
pub struct Reservation {
    limit: usize,
    bytes: usize,
}

impl Reservation {
    /// A reservation of nothing, with a limit of `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self { limit, bytes: 0 }
    }

    /// The bytes the operator holds.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The limit of the operator.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// The operator would hold `bytes` more: past its limit the error asks it to spill.
    pub fn try_grow(&mut self, bytes: usize) -> Result<(), MemoryError> {
        let requested = self.bytes + bytes;
        if requested > self.limit {
            return Err(MemoryError::OperatorLimit { requested, limit: self.limit });
        }
        self.bytes = requested;
        Ok(())
    }

    /// The operator holds `bytes` more whatever its limit, as the one batch it must keep to advance.
    pub fn grow(&mut self, bytes: usize) {
        self.bytes += bytes;
    }

    /// The operator gave back `bytes`.
    pub fn shrink(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
    }

    /// The operator holds nothing.
    pub fn clear(&mut self) {
        self.bytes = 0;
    }
}
