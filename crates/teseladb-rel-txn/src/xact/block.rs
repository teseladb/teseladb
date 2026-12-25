//! Translated from access/transam/xact.c of the reference (see NOTICE): the state of the transaction block, which the
//! statements that begin, end and nest transactions change, and which the end of each statement acts on. What starts,
//! commits and undoes the transactions themselves is the service [`Txn`](teseladb_rel_core::Txn).

use teseladb_rel_core::services::{Isolation, TxnModes};
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};

/// The states of a level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Default,
    Started,
    Begin,
    InProgress,
    ImplicitInProgress,
    End,
    Abort,
    AbortEnd,
    AbortPending,
    Prepare,
    SubBegin,
    SubInProgress,
    SubRelease,
    SubCommit,
    SubAbort,
    SubAbortEnd,
    SubAbortPending,
    SubRestart,
    SubAbortRestart,
}

impl State {
    /// As the errors that nobody should see name it.
    fn name(self) -> &'static str {
        match self {
            State::Default => "DEFAULT",
            State::Started => "STARTED",
            State::Begin => "BEGIN",
            State::InProgress => "INPROGRESS",
            State::ImplicitInProgress => "IMPLICIT_INPROGRESS",
            State::End => "END",
            State::Abort => "ABORT",
            State::AbortEnd => "ABORT_END",
            State::AbortPending => "ABORT_PENDING",
            State::Prepare => "PREPARE",
            State::SubBegin => "SUBBEGIN",
            State::SubInProgress => "SUBINPROGRESS",
            State::SubRelease => "SUBRELEASE",
            State::SubCommit => "SUBCOMMIT",
            State::SubAbort => "SUBABORT",
            State::SubAbortEnd => "SUBABORT_END",
            State::SubAbortPending => "SUBABORT_PENDING",
            State::SubRestart => "SUBRESTART",
            State::SubAbortRestart => "SUBABORT_RESTART",
        }
    }
}

/// One level of the stack of transactions.
#[derive(Clone, Debug, Default)]
struct Level {
    state: State,
    /// The name of the savepoint.
    name: Option<String>,
}

/// The block of the session.
#[derive(Debug)]
struct Block {
    /// The first one is that of the transaction.
    levels: Vec<Level>,
    /// `AND CHAIN`.
    chain: bool,
    /// The modes of the transaction, once it was undone and before its block ends.
    failed: Option<TxnModes>,
    /// The name of `PREPARE TRANSACTION`.
    prepare: Option<String>,
}

impl Default for Block {
    fn default() -> Block {
        Block { levels: vec![Level::default()], chain: false, failed: None, prepare: None }
    }
}

impl Block {
    fn state(&self) -> State {
        self.levels.last().map_or(State::Default, |l| l.state)
    }

    fn set(&mut self, state: State) {
        if let Some(l) = self.levels.last_mut() {
            l.state = state;
        }
    }

    fn push(&mut self, name: Option<&str>) {
        self.levels.push(Level { state: State::SubBegin, name: name.map(str::to_owned) });
    }
}

fn block(s: &mut Session) -> &mut Block {
    s.slot::<Block>()
}

#[cold]
fn unexpected(function: &str, state: State) -> SqlError {
    let e = SqlError::internal(format!("{function}: unexpected state {}", state.name()));
    SqlError { severity: Severity::Fatal, ..e }
}

fn only_in_blocks(severity: Severity, statement: &str) -> SqlError {
    let message = format!("{statement} can only be used in transaction blocks");
    SqlError::message(severity, states::NO_ACTIVE_SQL_TRANSACTION, message)
}

fn no_transaction() -> SqlError {
    let message = "there is no transaction in progress";
    SqlError::message(Severity::Warning, states::NO_ACTIVE_SQL_TRANSACTION, message)
}

fn no_savepoint(name: &str) -> SqlError {
    let message = format!("savepoint \"{name}\" does not exist");
    SqlError::new(states::S_E_INVALID_SPECIFICATION, message)
}

/// The level of isolation a name of a variable says.
pub fn isolation_named(name: &str) -> Option<Isolation> {
    Some(match name {
        "read uncommitted" => Isolation::ReadUncommitted,
        "read committed" => Isolation::ReadCommitted,
        "repeatable read" => Isolation::RepeatableRead,
        "serializable" => Isolation::Serializable,
        _ => return None,
    })
}

/// Starts a transaction with the modes a session gives its transactions.
fn start(s: &mut Session) -> SqlResult<()> {
    let level = s.guc.get("default_transaction_isolation").and_then(isolation_named);
    let read_only = s.guc.on("default_transaction_read_only", false);
    let deferrable = s.guc.on("default_transaction_deferrable", false);
    s.txn().begin(s, level.unwrap_or_default(), read_only, deferrable)
}

/// The modes of the transaction that ends, for the one `AND CHAIN` begins. One that failed no longer has them.
fn modes(s: &mut Session) -> TxnModes {
    if let Some(modes) = block(s).failed.take() {
        return modes;
    }
    let txn = s.txn();
    TxnModes {
        isolation: Some(txn.isolation(s)),
        read_only: Some(txn.read_only(s)),
        deferrable: Some(txn.deferrable(s)),
    }
}

/// The transaction ended: the next one begins, if it was asked for, with the modes of this one.
fn ended(s: &mut Session, modes: TxnModes) -> SqlResult<()> {
    let b = block(s);
    b.set(State::Default);
    if !std::mem::take(&mut b.chain) {
        return Ok(());
    }
    let isolation = modes.isolation.unwrap_or_default();
    let (read_only, deferrable) = (modes.read_only, modes.deferrable);
    s.txn().begin(s, isolation, read_only == Some(true), deferrable == Some(true))?;
    block(s).set(State::InProgress);
    Ok(())
}

/// Commits the transaction. If it cannot, the state is still that of a transaction in course, which
/// [`abort_current_transaction`] undoes.
fn commit(s: &mut Session) -> SqlResult<()> {
    let modes = modes(s);
    s.txn().commit(s)?;
    ended(s, modes)
}

fn prepare(s: &mut Session) -> SqlResult<()> {
    let name = block(s).prepare.take().unwrap_or_default();
    s.txn().prepare(s, &name)?;
    block(s).set(State::Default);
    Ok(())
}

fn pop(s: &mut Session) {
    let b = block(s);
    if b.levels.len() > 1 {
        b.levels.pop();
    }
}

fn commit_sub(s: &mut Session) -> SqlResult<()> {
    s.txn().sub_commit(s)?;
    pop(s);
    Ok(())
}

/// Before each statement: starts a transaction if there is none.
pub fn start_transaction_command(s: &mut Session) -> SqlResult<()> {
    match block(s).state() {
        State::Default => {
            start(s)?;
            block(s).set(State::Started);
            Ok(())
        }
        State::InProgress
        | State::ImplicitInProgress
        | State::SubInProgress
        | State::Abort
        | State::SubAbort => Ok(()),
        state => Err(unexpected("StartTransactionCommand", state)),
    }
}

/// After each statement that went well: does what the statement left asked for.
pub fn commit_transaction_command(s: &mut Session) -> SqlResult<()> {
    loop {
        match block(s).state() {
            state @ State::Default => return Err(unexpected("CommitTransactionCommand", state)),
            State::Started | State::End => return commit(s),
            State::Begin => {
                block(s).set(State::InProgress);
                return Ok(());
            }
            State::InProgress | State::ImplicitInProgress | State::SubInProgress => {
                return s.txn().command_counter_increment(s);
            }
            State::Abort | State::SubAbort => return Ok(()),
            // The transaction was undone when the statement failed.
            State::AbortEnd => {
                let modes = modes(s);
                return ended(s, modes);
            }
            State::AbortPending => {
                let modes = modes(s);
                s.txn().rollback(s)?;
                return ended(s, modes);
            }
            State::Prepare => return prepare(s),
            State::SubBegin => {
                s.txn().sub_begin(s)?;
                block(s).set(State::SubInProgress);
                return Ok(());
            }
            State::SubRelease => {
                while block(s).state() == State::SubRelease {
                    commit_sub(s)?;
                }
                return Ok(());
            }
            State::SubCommit => {
                while block(s).state() == State::SubCommit {
                    commit_sub(s)?;
                }
                return match block(s).state() {
                    State::End => commit(s),
                    State::Prepare => prepare(s),
                    state => Err(unexpected("CommitTransactionCommand", state)),
                };
            }
            State::SubAbortEnd => pop(s),
            State::SubAbortPending => {
                s.txn().sub_abort(s)?;
                pop(s);
            }
            state @ (State::SubRestart | State::SubAbortRestart) => {
                if state == State::SubRestart {
                    s.txn().sub_abort(s)?;
                }
                s.txn().sub_begin(s)?;
                block(s).set(State::SubInProgress);
                return Ok(());
            }
        }
    }
}

/// After a statement that failed: undoes the innermost transaction, and leaves the block waiting for its end.
pub fn abort_current_transaction(s: &mut Session) -> SqlResult<()> {
    loop {
        match block(s).state() {
            State::Default => {
                return if s.txn().depth(s) > 0 { s.txn().rollback(s) } else { Ok(()) };
            }
            State::Started
            | State::ImplicitInProgress
            | State::Begin
            | State::End
            | State::AbortPending
            | State::Prepare => {
                let b = block(s);
                b.set(State::Default);
                b.prepare = None;
                return s.txn().rollback(s);
            }
            State::InProgress => {
                let modes = modes(s);
                let b = block(s);
                b.set(State::Abort);
                b.failed = Some(modes);
                return s.txn().rollback(s);
            }
            State::Abort | State::SubAbort => return Ok(()),
            State::AbortEnd => {
                let b = block(s);
                b.set(State::Default);
                b.failed = None;
                return Ok(());
            }
            State::SubInProgress => {
                block(s).set(State::SubAbort);
                return s.txn().sub_abort(s);
            }
            // The subtransaction is not there yet.
            State::SubBegin | State::SubAbortEnd | State::SubAbortRestart => pop(s),
            State::SubRelease | State::SubCommit | State::SubAbortPending | State::SubRestart => {
                pop(s);
                s.txn().sub_abort(s)?;
            }
        }
    }
}

/// `BEGIN`.
pub fn begin_transaction_block(s: &mut Session) -> SqlResult<()> {
    match block(s).state() {
        State::Started | State::ImplicitInProgress => block(s).set(State::Begin),
        State::InProgress | State::SubInProgress | State::Abort | State::SubAbort => {
            let message = "there is already a transaction in progress";
            let code = states::ACTIVE_SQL_TRANSACTION;
            s.notice(SqlError::message(Severity::Warning, code, message));
        }
        state => return Err(unexpected("BeginTransactionBlock", state)),
    }
    Ok(())
}

/// `PREPARE TRANSACTION`. `false` when the block was failed or was none, and nothing is prepared.
pub fn prepare_transaction_block(s: &mut Session, gid: &str) -> SqlResult<bool> {
    let result = end_transaction_block(s, false)?;
    let b = block(s);
    if result && b.levels[0].state == State::End {
        b.prepare = Some(gid.to_owned());
        b.levels[0].state = State::Prepare;
        return Ok(true);
    }
    Ok(false)
}

/// Marks each subtransaction for its end and gives the state of the transaction.
fn mark_levels(
    b: &mut Block,
    function: &str,
    next: impl Fn(State) -> Option<State>,
) -> SqlResult<State> {
    for l in b.levels[1..].iter_mut().rev() {
        l.state = next(l.state).ok_or_else(|| unexpected(function, l.state))?;
    }
    Ok(b.levels[0].state)
}

/// What undoes a level at the end of its block: it was undone when it failed, or it is now.
fn undo(state: State) -> Option<State> {
    match state {
        State::SubInProgress => Some(State::SubAbortPending),
        State::SubAbort => Some(State::SubAbortEnd),
        _ => None,
    }
}

/// `COMMIT`. `false` when the transaction had failed and is undone instead.
pub fn end_transaction_block(s: &mut Session, chain: bool) -> SqlResult<bool> {
    const NAME: &str = "EndTransactionBlock";
    let result = match block(s).state() {
        State::InProgress => {
            block(s).set(State::End);
            true
        }
        state @ (State::ImplicitInProgress | State::Started) => {
            if chain {
                return Err(only_in_blocks(Severity::Error, "COMMIT AND CHAIN"));
            }
            s.notice(no_transaction());
            if state == State::ImplicitInProgress {
                block(s).set(State::End);
            }
            true
        }
        State::Abort => {
            block(s).set(State::AbortEnd);
            false
        }
        State::SubInProgress => {
            let b = block(s);
            let next = |l| (l == State::SubInProgress).then_some(State::SubCommit);
            match mark_levels(b, NAME, next)? {
                State::InProgress => b.levels[0].state = State::End,
                state => return Err(unexpected(NAME, state)),
            }
            true
        }
        State::SubAbort => {
            undo_levels(block(s), NAME)?;
            false
        }
        state => return Err(unexpected(NAME, state)),
    };
    block(s).chain = chain;
    Ok(result)
}

fn undo_levels(b: &mut Block, function: &str) -> SqlResult<()> {
    b.levels[0].state = match mark_levels(b, function, undo)? {
        State::InProgress => State::AbortPending,
        State::Abort => State::AbortEnd,
        state => return Err(unexpected(function, state)),
    };
    Ok(())
}

/// `ROLLBACK`.
pub fn user_abort_transaction_block(s: &mut Session, chain: bool) -> SqlResult<()> {
    const NAME: &str = "UserAbortTransactionBlock";
    match block(s).state() {
        State::InProgress => block(s).set(State::AbortPending),
        State::Abort => block(s).set(State::AbortEnd),
        State::SubInProgress | State::SubAbort => undo_levels(block(s), NAME)?,
        State::Started | State::ImplicitInProgress => {
            if chain {
                return Err(only_in_blocks(Severity::Error, "ROLLBACK AND CHAIN"));
            }
            s.notice(no_transaction());
            block(s).set(State::AbortPending);
        }
        state => return Err(unexpected(NAME, state)),
    }
    block(s).chain = chain;
    Ok(())
}

/// The statements of one message of the client are one transaction.
pub fn begin_implicit_transaction_block(s: &mut Session) {
    let b = block(s);
    if b.state() == State::Started {
        b.set(State::ImplicitInProgress);
    }
}

/// The end of the message.
pub fn end_implicit_transaction_block(s: &mut Session) {
    let b = block(s);
    if b.state() == State::ImplicitInProgress {
        b.set(State::Started);
    }
}

/// `SAVEPOINT`.
pub fn define_savepoint(s: &mut Session, name: &str) -> SqlResult<()> {
    match block(s).state() {
        State::InProgress | State::SubInProgress => {
            block(s).push(Some(name));
            Ok(())
        }
        State::ImplicitInProgress => Err(only_in_blocks(Severity::Error, "SAVEPOINT")),
        state => Err(unexpected("DefineSavepoint", state)),
    }
}

/// The level of a savepoint. The reference also numbers the levels of the savepoints, always with the same number.
fn savepoint(b: &Block, name: &str) -> SqlResult<usize> {
    let found = b.levels.iter().rposition(|l| l.name.as_deref() == Some(name));
    found.ok_or_else(|| no_savepoint(name))
}

/// `RELEASE SAVEPOINT`.
pub fn release_savepoint(s: &mut Session, name: &str) -> SqlResult<()> {
    let b = block(s);
    match b.state() {
        State::InProgress => Err(no_savepoint(name)),
        State::ImplicitInProgress => Err(only_in_blocks(Severity::Error, "RELEASE SAVEPOINT")),
        State::SubInProgress => {
            let at = savepoint(b, name)?;
            b.levels[at..].iter_mut().for_each(|l| l.state = State::SubRelease);
            Ok(())
        }
        state => Err(unexpected("ReleaseSavepoint", state)),
    }
}

/// `ROLLBACK TO SAVEPOINT`.
pub fn rollback_to_savepoint(s: &mut Session, name: &str) -> SqlResult<()> {
    const NAME: &str = "RollbackToSavepoint";
    let b = block(s);
    match b.state() {
        State::InProgress | State::Abort => return Err(no_savepoint(name)),
        State::ImplicitInProgress => {
            return Err(only_in_blocks(Severity::Error, "ROLLBACK TO SAVEPOINT"));
        }
        State::SubInProgress | State::SubAbort => {}
        state => return Err(unexpected(NAME, state)),
    }
    let at = savepoint(b, name)?;
    for l in &mut b.levels[at + 1..] {
        l.state = undo(l.state).ok_or_else(|| unexpected(NAME, l.state))?;
    }
    let target = &mut b.levels[at];
    target.state = match target.state {
        State::SubInProgress => State::SubRestart,
        State::SubAbort => State::SubAbortRestart,
        state => return Err(unexpected(NAME, state)),
    };
    Ok(())
}

/// Begins a transaction inside the current one for a function that catches its errors.
pub fn begin_internal_sub_transaction(s: &mut Session, name: Option<&str>) -> SqlResult<()> {
    match block(s).state() {
        State::Started
        | State::InProgress
        | State::ImplicitInProgress
        | State::End
        | State::Prepare
        | State::SubInProgress => block(s).push(name),
        state => return Err(unexpected("BeginInternalSubTransaction", state)),
    }
    commit_transaction_command(s)?;
    start_transaction_command(s)
}

/// Joins the innermost transaction to the one that holds it.
pub fn release_current_sub_transaction(s: &mut Session) -> SqlResult<()> {
    match block(s).state() {
        State::SubInProgress => commit_sub(s),
        state => Err(SqlError::internal(format!(
            "ReleaseCurrentSubTransaction: unexpected state {}",
            state.name()
        ))),
    }
}

/// Undoes the innermost transaction and goes back to the one that holds it.
pub fn rollback_and_release_current_sub_transaction(s: &mut Session) -> SqlResult<()> {
    match block(s).state() {
        State::SubInProgress => s.txn().sub_abort(s)?,
        State::SubAbort => {}
        state => return Err(unexpected("RollbackAndReleaseCurrentSubTransaction", state)),
    }
    pop(s);
    Ok(())
}

/// The connection ends, or its transactions do whatever their state.
pub fn abort_out_of_any_transaction(s: &mut Session) -> SqlResult<()> {
    *block(s) = Block::default();
    // The service undoes the transactions inside with the one that holds them.
    if s.txn().depth(s) > 0 { s.txn().rollback(s) } else { Ok(()) }
}

/// Whether a client opened a block, or a statement is part of one.
pub fn is_transaction_block(s: &mut Session) -> bool {
    !matches!(block(s).state(), State::Default | State::Started)
}

/// Whether there is a transaction, of a block or of a statement.
pub fn is_transaction_or_transaction_block(s: &mut Session) -> bool {
    block(s).state() != State::Default
}

/// Whether the innermost transaction is inside another.
pub fn is_sub_transaction(s: &mut Session) -> bool {
    block(s).levels.len() >= 2
}

/// Whether the block failed: only its end, or a savepoint, are taken.
pub fn is_aborted_transaction_block_state(s: &mut Session) -> bool {
    matches!(block(s).state(), State::Abort | State::SubAbort)
}

/// What a client is told the block is in: idle, in a transaction or in a failed one.
pub fn transaction_block_status_code(s: &mut Session) -> char {
    match block(s).state() {
        State::Default | State::Started => 'I',
        State::Begin
        | State::SubBegin
        | State::InProgress
        | State::ImplicitInProgress
        | State::SubInProgress
        | State::End
        | State::SubRelease
        | State::SubCommit
        | State::Prepare => 'T',
        State::Abort
        | State::SubAbort
        | State::AbortEnd
        | State::SubAbortEnd
        | State::AbortPending
        | State::SubAbortPending
        | State::SubRestart
        | State::SubAbortRestart => 'E',
    }
}

/// Fails for a statement that cannot be undone if it could be, being part of a transaction.
pub fn prevent_in_transaction_block(
    s: &mut Session,
    top_level: bool,
    statement: &str,
) -> SqlResult<()> {
    let refused = |what: &str| {
        Err(SqlError::new(states::ACTIVE_SQL_TRANSACTION, format!("{statement} cannot {what}")))
    };
    if is_transaction_block(s) {
        return refused("run inside a transaction block");
    }
    if is_sub_transaction(s) {
        return refused("run inside a subtransaction");
    }
    if !top_level {
        return refused("be executed from a function or procedure");
    }
    Ok(())
}

/// Warns that a statement does nothing outside a block.
pub fn warn_no_transaction_block(s: &mut Session, top_level: bool, statement: &str) {
    if !is_in_transaction_block(s, top_level) {
        s.notice(only_in_blocks(Severity::Warning, statement));
    }
}

/// Fails for a statement that makes no sense outside a block.
pub fn require_transaction_block(
    s: &mut Session,
    top_level: bool,
    statement: &str,
) -> SqlResult<()> {
    if is_in_transaction_block(s, top_level) {
        return Ok(());
    }
    Err(only_in_blocks(Severity::Error, statement))
}

/// Whether what a statement does may be undone after it ends.
pub fn is_in_transaction_block(s: &mut Session, top_level: bool) -> bool {
    is_transaction_block(s) || is_sub_transaction(s) || !top_level
}

#[cfg(test)]
mod tests;
