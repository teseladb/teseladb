//! The threads of the SQL sessions over an engine (027 FR-013, FR-015): what a message waits for gives the shard to the
//! others, its stack has the size that was asked for, and past the bound a message waits for a thread.
#![cfg(target_os = "linux")]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::ExceptionPtr;
use teseladb::engine::core::sleep::sleep_steady;
use teseladb_io::engine::stacks::{Kind, most_threads_of, threads_of, waiting_of};
use teseladb_server::shard_client::block_on;
use teseladb_server::sql_thread;

/// Goes down until the stack that is left is under a limit, and says how deep it went.
fn descend(limit: usize) -> usize {
    let frame = std::hint::black_box([1u8; 1024]);
    if sql_thread::stack_left() <= limit {
        return 0;
    }
    descend(limit) + usize::from(frame[0])
}

#[test]
fn a_message_that_waits_gives_the_shard_to_another() {
    let order = block_on(|| {
        make_coroutine(async move {
            let done = Rc::new(Cell::new(false));
            let seen = done.clone();
            let waits = sql_thread::run(None, move || {
                let waited = sql_thread::wait(sleep_steady(Duration::from_millis(50)));
                (waited.is_ok(), seen.get())
            });
            sql_thread::run(None, move || done.set(true)).await?;
            waits.await
        })
    });
    assert_eq!(order.expect("the engine ran them"), (true, true));
}

#[test]
fn a_message_knows_the_stack_it_has_left() {
    let (left, deep) =
        block_on(|| sql_thread::run(None, || (sql_thread::stack_left(), descend(64 << 10))))
            .expect("the engine ran it");
    assert!(left <= sql_thread::DEFAULT_STACK && left > sql_thread::DEFAULT_STACK - (32 << 10));
    assert!(deep > 50, "it went {deep} calls down");
}

#[test]
fn an_error_of_the_engine_is_an_error_of_the_statement() {
    let told = block_on(|| {
        sql_thread::run(None, || {
            let fails = make_coroutine(async {
                Err::<(), _>(ExceptionPtr::from(std::io::Error::other("the disk is gone")))
            });
            sql_thread::wait(fails).expect_err("it failed").message
        })
    });
    assert_eq!(told.expect("the engine ran it"), "the disk is gone");
}

#[test]
fn past_the_bound_a_message_waits_for_a_thread() {
    let (threads, waiting, most, ran) = block_on(|| {
        make_coroutine(async move {
            let most = most_threads_of(Kind::Sessions);
            // Without a bound, where the memory of the engine is not counted, none waits.
            let all = most.min(200) + 5;
            let ran = Rc::new(Cell::new(0));
            let message = || {
                let ran = ran.clone();
                sql_thread::run(None, move || {
                    sql_thread::sleep(20_000);
                    ran.set(ran.get() + 1);
                })
            };
            let messages: Vec<_> = (0..all).map(|_| message()).collect();
            let seen = (threads_of(Kind::Sessions), waiting_of(Kind::Sessions));
            for message in messages {
                message.await?;
            }
            Ok::<_, ExceptionPtr>((seen.0, seen.1, most, ran.get() == all))
        })
    })
    .expect("the engine ran them");
    assert!(threads <= most);
    assert_eq!(waiting > 0, threads == most);
    assert!(ran);
}
