//! The trace of a stall is written from the stall detector's signal handler, which may interrupt the allocator in
//! the middle of a call: writing it must neither allocate nor free. It named the task's scheduling group with a copy
//! of the name, and a name longer than the 14 bytes an `Sstring` keeps inline was allocated and freed in the handler.
//! When the signal came while the shard was freeing (a search index dropping its graph after writing its file), the
//! free in the handler entered the allocator again and the node aborted (`SmallPool::trim_free_list`, `embed_build`'s
//! changed-index test, 8-12-2026). `stall_detector_test` counts the allocations of a report; this test also counts
//! its frees, the call that aborted, and checks that the counters see a copy of the name, so that it cannot pass on
//! counters that never move.
#![cfg(target_os = "linux")]

use teseladb::engine::core::future::ExceptionPtr;
use teseladb::engine::core::future::make_ready_future;
use teseladb::engine::core::memory;
use teseladb::engine::core::reactor::{
    create_scheduling_group_with_shares as create_scheduling_group, destroy_scheduling_group,
    print_with_backtrace,
};
use teseladb::engine::core::sstring::Sstring;
use teseladb::engine::core::thread::async_ as thread_async;
use teseladb::engine::core::with_scheduling_group::with_scheduling_group;
use teseladb::engine::util::defer::defer;
use teseladb::engine_test_case;

/// A group name longer than an `Sstring` keeps inline.
const LONG_NAME: &str = "a long scheduling group name";

engine_test_case!(the_trace_of_a_stall_neither_allocates_nor_frees, {
    thread_async(move || -> Result<(), ExceptionPtr> {
        let sg = create_scheduling_group(Sstring::from(LONG_NAME), 100.0).get()?;
        let _cleanup =
            defer(move || destroy_scheduling_group(sg).get().expect("destroy_scheduling_group"));
        with_scheduling_group(sg, || {
            // Once, so that whatever the first trace sets up is set up.
            print_with_backtrace("stall trace test, warming up", true, false);
            let before = memory::stats();
            print_with_backtrace("stall trace test", true, false);
            let after = memory::stats();
            let (mallocs, frees) =
                (after.mallocs() - before.mallocs(), after.frees() - before.frees());
            assert_eq!((mallocs, frees), (0, 0), "allocations and frees while writing the trace");
            // The counters see a copy of the long name and its free: the test would not pass with counters that
            // never move.
            let copied = memory::stats();
            drop(std::hint::black_box(Sstring::from(LONG_NAME)));
            let freed = memory::stats();
            let counted = (freed.mallocs() - copied.mallocs(), freed.frees() - copied.frees());
            assert_eq!(
                counted,
                (1, 1),
                "allocations and frees counted for a copy of the long name"
            );
            make_ready_future(())
        })
        .get()?;
        Ok(())
    })
});
