//! Entry point of the `memory_release_period_test` program in
//! `tests/memory_release_period_test.rs`. The engine runs on Linux only; on other targets this
//! is an empty program.

#[cfg(target_os = "linux")]
#[path = "../memory_release_period_test.rs"]
mod program;

fn main() {
    #[cfg(target_os = "linux")]
    program::main();
}
