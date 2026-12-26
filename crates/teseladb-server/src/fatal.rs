//! What ends a node at once: a state from which it cannot go on, and in which writing anything more would be worse than
//! stopping.

/// Says why on the standard error and ends the process. Nothing that waited for the disk gets there: what the node finds
/// when it comes back is what was written before.
pub(crate) fn stop(why: &str) -> ! {
    eprintln!("the node stops: {why}");
    std::process::abort()
}
