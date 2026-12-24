//! The values a transaction adds to an enumerated type that was there before it.

use crate::datum::Oid;
use crate::{HashSet, SqlResult, session::Session};

/// The values added by the transaction in course. None of them can be used until it commits, because an index could keep
/// one that no catalog has.
#[derive(Default)]
struct Uncommitted(HashSet<Oid>);

/// Notes a new value until the end of the transaction. A type made in the same transaction does not need it.
pub fn add_uncommitted(s: &mut Session, value: Oid) -> SqlResult<()> {
    s.slot::<Uncommitted>().0.insert(value);
    let txn = s.txn();
    txn.at_end(
        s,
        Box::new(|s, _| {
            s.slot::<Uncommitted>().0.clear();
            Ok(())
        }),
    );
    Ok(())
}

/// Whether a value was added by the transaction in course.
pub fn is_uncommitted(s: &mut Session, value: Oid) -> bool {
    s.slot::<Uncommitted>().0.contains(&value)
}
