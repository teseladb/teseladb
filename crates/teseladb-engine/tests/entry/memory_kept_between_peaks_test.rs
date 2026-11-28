//! Entry point of the `memory_kept_between_peaks_test` program in
//! `tests/memory_kept_between_peaks_test.rs`. The engine runs on Linux only; on other targets
//! this is an empty program.

#[cfg(target_os = "linux")]
#[path = "../memory_kept_between_peaks_test.rs"]
mod program;

fn main() {
    #[cfg(target_os = "linux")]
    program::main();
}
