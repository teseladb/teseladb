//! The memory of a statement is what its buffers reserve (025 FR-034): a buffer counts in the account that was
//! current when it was reserved, and gives its bytes back to it when it is freed, wherever that happens.

use teseladb_columns::account::{MemoryAccount, MemoryError, Reservation, SqlShare};
use teseladb_columns::array::{Array, Int64Array, StringArray};
use teseladb_columns::buffer::MutableBuffer;

#[test]
fn the_buffers_of_a_statement_count_in_its_account_and_return_when_freed() {
    let account = MemoryAccount::new(1 << 30);
    let array = {
        let _entered = account.enter();
        Int64Array::from_iter_values(0..1_000_000)
    };
    assert!(account.used() >= 8_000_000, "{}", account.used());
    assert_eq!(account.used(), account.peak());
    drop(array);
    assert_eq!(account.used(), 0);
    assert!(account.peak() >= 8_000_000);
}

#[test]
fn a_buffer_reserved_outside_a_statement_counts_nowhere() {
    let account = MemoryAccount::new(1 << 30);
    let array = StringArray::from_iter_values((0..1000).map(|n| n.to_string()));
    assert_eq!(account.used(), 0);
    assert!(MemoryAccount::current().is_none());
    assert_eq!(array.len(), 1000);
}

#[test]
fn a_buffer_that_grows_charges_its_growth_and_one_freed_later_returns_to_its_own_statement() {
    let first = MemoryAccount::new(1 << 30);
    let second = MemoryAccount::new(1 << 30);
    let mut buffer = {
        let _entered = first.enter();
        let mut buffer = MutableBuffer::new(64);
        buffer.extend_from_slice(&[7u8; 10_000]);
        buffer
    };
    let grown = first.used();
    assert!(grown >= 10_000, "{grown}");
    {
        let _entered = second.enter();
        buffer.extend_from_slice(&[1u8; 100_000]);
        drop(buffer);
    }
    assert_eq!(first.used(), 0, "the growth and the free went to the account that reserved it");
    assert_eq!(second.used(), 0);
}

#[test]
fn a_buffer_that_outlives_its_statement_charges_no_later_account() {
    let array = {
        let account = MemoryAccount::new(1 << 30);
        let _entered = account.enter();
        Int64Array::from_iter_values(0..10_000)
    };
    // The account ended; a new one may take its place in the registry and must not see this buffer's bytes.
    let next = MemoryAccount::new(1 << 30);
    drop(array);
    assert_eq!(next.used(), 0);
}

#[test]
fn a_statement_that_ends_before_its_buffers_gives_the_share_back_what_they_held() {
    // A statement run whole: its account goes with its operators, its answer's batches are read and freed after.
    let share = SqlShare::new(1 << 30);
    let array = {
        let account = MemoryAccount::in_share(1 << 30, share.clone());
        let _entered = account.enter();
        Int64Array::from_iter_values(0..10_000)
    };
    assert_eq!(share.used(), 0, "the share holds nothing once the statement ended");
    let next = MemoryAccount::in_share(1 << 30, share.clone());
    drop(array);
    assert_eq!((share.used(), next.used()), (0, 0), "and freeing the batches gives nothing twice");
    let kept = {
        let _entered = next.enter();
        Int64Array::from_iter_values(0..1_000)
    };
    assert!(share.used() >= 8_000);
    drop(kept);
    assert_eq!(share.used(), 0);
}

#[test]
fn entering_an_account_inside_another_gives_the_first_back() {
    let outer = MemoryAccount::new(1 << 30);
    let inner = MemoryAccount::new(1 << 30);
    let _outer = outer.enter();
    {
        let _inner = inner.enter();
        assert!(MemoryAccount::current().is_some_and(|current| current.limit() == inner.limit()));
    }
    let kept = Int64Array::from_iter_values(0..1000);
    assert!(outer.used() >= 8000);
    assert_eq!(inner.used(), 0);
    drop(kept);
}

#[test]
fn a_statement_over_the_node_limit_is_refused_with_exceeded_memory_limit() {
    let account = MemoryAccount::new(100_000);
    let array = {
        let _entered = account.enter();
        Int64Array::from_iter_values(0..100_000)
    };
    let error = account.check().expect_err("over the limit");
    assert!(matches!(error, MemoryError::StatementLimit { .. }), "{error}");
    assert_eq!(error.code(), 146);
    assert!(!error.asks_to_spill());
    drop(array);
    assert!(account.check().is_ok());
}

#[test]
fn the_statements_of_a_shard_share_a_part_that_reserves_nothing_at_rest_and_has_a_ceiling() {
    let share = SqlShare::new(1_000_000);
    assert_eq!(share.used(), 0);
    let first = MemoryAccount::in_share(1 << 30, share.clone());
    let second = MemoryAccount::in_share(1 << 30, share.clone());
    let a = {
        let _entered = first.enter();
        Int64Array::from_iter_values(0..100_000)
    };
    let b = {
        let _entered = second.enter();
        Int64Array::from_iter_values(0..100_000)
    };
    assert_eq!(share.used(), first.used() + second.used());
    assert!(share.is_full());
    let error = first.check().expect_err("the share is at its ceiling");
    assert!(error.asks_to_spill(), "{error}");
    drop((a, b));
    assert_eq!(share.used(), 0);
    assert!(share.peak() >= 1_600_000);
    assert_eq!(share.ceiling(), 1_000_000);
    assert!(first.share().is_some());
}

#[test]
fn an_operator_past_its_limit_is_asked_to_spill() {
    let mut reservation = Reservation::new(1000);
    reservation.try_grow(600).expect("within the limit");
    let error = reservation.try_grow(600).expect_err("past the limit");
    assert_eq!(error, MemoryError::OperatorLimit { requested: 1200, limit: 1000 });
    assert!(error.asks_to_spill());
    reservation.grow(600);
    assert_eq!(reservation.bytes(), 1200);
    reservation.shrink(1000);
    assert_eq!((reservation.bytes(), reservation.limit()), (200, 1000));
    reservation.clear();
    assert_eq!(reservation.bytes(), 0);
    assert!(error.to_string().contains("1200"));
}
