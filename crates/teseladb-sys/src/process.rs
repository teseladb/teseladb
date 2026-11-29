//! Signals between processes (023 FR-031, FR-032): blocking the stop signals in the calling
//! thread, so that the threads it starts inherit the mask and only the engine's shard 0, which
//! unblocks them when it registers its handlers, receives them; and sending a stop signal to
//! another process (the parent of `teseladb dev` to its nodes, the tests to theirs). Handling
//! them is the engine's.
//!
//! And the threads of the background (012 FR-037): one that takes the CPU the others leave.

use std::io;

/// `SIGINT`.
const SIGINT: i32 = 2;
/// `SIGTERM`.
const SIGTERM: i32 = 15;
/// `SIG_BLOCK` of `pthread_sigmask`.
const SIG_BLOCK: i32 = 0;
/// `SIG_UNBLOCK` of `pthread_sigmask`.
const SIG_UNBLOCK: i32 = 1;
/// The policy of the system's scheduler for the threads that run when no other does: a thread
/// of any other policy that wakes on the CPU of one of them takes the CPU at once. A thread of
/// the lowest ordinary priority keeps its turn of the CPU against a thread that wakes (2.8 ms
/// with the scheduler of Linux 7.0), which is what a shard that wakes would wait.
const SCHED_IDLE: i32 = 5;

/// The parameter of `sched_setscheduler`: the priority, which is 0 for [`SCHED_IDLE`].
#[repr(C)]
struct SchedParam {
    sched_priority: i32,
}
/// Words of a `cpu_set_t`: 1,024 CPUs.
const CPU_SET_WORDS: usize = 16;

/// `sigset_t` of glibc and musl: 1024 bits.
#[repr(C)]
struct SigSet([u64; 16]);

unsafe extern "C" {
    fn sigemptyset(set: *mut SigSet) -> i32;
    fn sigaddset(set: *mut SigSet, signo: i32) -> i32;
    fn sigismember(set: *const SigSet, signo: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const SigSet, old: *mut SigSet) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn sched_setscheduler(pid: i32, policy: i32, param: *const SchedParam) -> i32;
    fn sched_setaffinity(pid: i32, size: usize, mask: *const u64) -> i32;
    fn sched_getaffinity(pid: i32, size: usize, mask: *mut u64) -> i32;
}

/// A stop signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// `SIGINT` (Ctrl-C).
    Interrupt,
    /// `SIGTERM`.
    Terminate,
}

impl Stop {
    /// Its number.
    pub fn number(self) -> i32 {
        match self {
            Stop::Interrupt => SIGINT,
            Stop::Terminate => SIGTERM,
        }
    }
}

/// A set with `SIGINT` and `SIGTERM`.
fn stop_set() -> SigSet {
    let mut set = SigSet([0; 16]);
    // SAFETY: `set` is a `sigset_t` of this system's size, valid during the calls; both numbers
    // are valid signals, so the calls cannot fail.
    unsafe {
        sigemptyset(&mut set);
        sigaddset(&mut set, SIGINT);
        sigaddset(&mut set, SIGTERM);
    }
    set
}

/// Changes the calling thread's mask for the stop signals.
fn mask(how: i32) -> io::Result<()> {
    let set = stop_set();
    // SAFETY: `set` is a valid `sigset_t` during the call; the old mask is not asked for.
    let rc = unsafe { pthread_sigmask(how, &set, std::ptr::null_mut()) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    Ok(())
}

/// Blocks `SIGINT` and `SIGTERM` in the calling thread, and in every thread it starts from now
/// on: they stay pending until a thread that unblocks them (the engine's shard 0) takes them.
///
/// # Errors
///
/// The error of `pthread_sigmask`.
pub fn block_stop_signals() -> io::Result<()> {
    mask(SIG_BLOCK)
}

/// Unblocks `SIGINT` and `SIGTERM` in the calling thread (a program that will not run an
/// engine, and the tests).
///
/// # Errors
///
/// The error of `pthread_sigmask`.
pub fn unblock_stop_signals() -> io::Result<()> {
    mask(SIG_UNBLOCK)
}

/// Whether the calling thread blocks `sig`.
pub fn blocks(sig: Stop) -> bool {
    let mut now = SigSet([0; 16]);
    // SAFETY: a null set leaves the mask as it is and `now` receives it; both are valid during
    // the calls.
    unsafe {
        pthread_sigmask(SIG_BLOCK, std::ptr::null(), &mut now);
        sigismember(&now, sig.number()) == 1
    }
}

/// Sends a stop signal to process `pid`.
///
/// # Errors
///
/// A `pid` that is not one, or the error of `kill` (no such process, not allowed).
pub fn send_stop(pid: u32, sig: Stop) -> io::Result<()> {
    let pid = i32::try_from(pid).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    if pid <= 0 {
        // 0 and negative numbers name process groups, not a process.
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    // SAFETY: `kill` takes two integers and keeps no pointers.
    if unsafe { kill(pid, sig.number()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The CPUs a thread may run on, as the system keeps them: a bit for each of 1,024 CPUs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpus([u64; CPU_SET_WORDS]);

impl Cpus {
    /// The CPUs of `list`; one past the 1,024th is left out.
    #[must_use]
    pub fn of(list: &[usize]) -> Cpus {
        let mut bits = [0u64; CPU_SET_WORDS];
        for &cpu in list.iter().filter(|&&cpu| cpu < CPU_SET_WORDS * 64) {
            bits[cpu / 64] |= 1 << (cpu % 64);
        }
        Cpus(bits)
    }

    /// The CPUs the calling thread may run on: for the thread that starts a node, those the
    /// node was given, which may be fewer than its container has.
    ///
    /// # Errors
    ///
    /// The error of `sched_getaffinity`.
    pub fn of_this_thread() -> io::Result<Cpus> {
        let mut bits = [0u64; CPU_SET_WORDS];
        // SAFETY: the mask is valid for writes of the size given during the call, which keeps
        // no pointer; 0 names the calling thread.
        let rc = unsafe { sched_getaffinity(0, std::mem::size_of_val(&bits), bits.as_mut_ptr()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Cpus(bits))
    }
}

/// Frees the calling thread to run on `cpus`, whatever CPU the thread that started it is pinned
/// to (a shard is pinned to its own), with the scheduling policy it has: for a thread of the node
/// that is not a shard and works when asked, as the device log's writer on a thread of its own
/// (012 FR-041).
///
/// # Errors
///
/// The error of `sched_setaffinity`.
pub fn run_on(cpus: &Cpus) -> io::Result<()> {
    // SAFETY: the mask is valid and of the size given during the call, which keeps no pointer;
    // 0 names the calling thread.
    let rc = unsafe { sched_setaffinity(0, std::mem::size_of_val(&cpus.0), cpus.0.as_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Makes the calling thread one of the background: free to run on `cpus`, whatever CPU the
/// thread that started it is pinned to, and with the idle policy of the system's scheduler
/// ([`SCHED_IDLE`]). It takes the CPU the other threads leave there, and one of them that wakes
/// takes it back at once. `cpus` are the node's own: asking the system for every CPU gave a
/// node started on some of its container's CPUs the rest of them too.
///
/// # Errors
///
/// The error of `sched_setaffinity` or of `sched_setscheduler`.
pub fn background_thread(cpus: &Cpus) -> io::Result<()> {
    run_on(cpus)?;
    let idle = SchedParam { sched_priority: 0 };
    // SAFETY: the parameter is valid during the call, which keeps no pointer; 0 names the
    // calling thread.
    if unsafe { sched_setscheduler(0, SCHED_IDLE, &raw const idle) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// The scheduling policy and the CPUs of the calling thread, as the system gives them.
    fn policy_and_cpus() -> (i32, String) {
        let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
        // The fields after the thread's name, which ends at the last `)`: the policy is the
        // forty-first of the line, the thirty-ninth after the name.
        let after_name = stat.rsplit_once(')').unwrap().1;
        let policy = after_name.split_whitespace().nth(38).unwrap().parse().unwrap();
        let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
        let cpus = status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).unwrap();
        (policy, cpus.trim().to_owned())
    }

    #[test]
    fn a_background_thread_runs_on_the_cpus_it_is_given_with_the_idle_policy() {
        // 012 FR-037. The thread that starts it is pinned to one CPU, as a shard is: the first
        // of those the process may use.
        let (process_cpus, pinned, background) = std::thread::spawn(|| {
            let process_cpus = policy_and_cpus().1;
            let given = Cpus::of_this_thread().unwrap();
            let first: usize = process_cpus.split(['-', ',']).next().unwrap().parse().unwrap();
            let mut one_cpu = [0u64; CPU_SET_WORDS];
            one_cpu[first / 64] = 1 << (first % 64);
            // SAFETY: a valid mask of the size given, for the calling thread.
            let rc =
                unsafe { sched_setaffinity(0, std::mem::size_of_val(&one_cpu), one_cpu.as_ptr()) };
            assert_eq!(rc, 0, "{}", io::Error::last_os_error());
            let pinned = policy_and_cpus().1;
            let background = std::thread::spawn(move || {
                background_thread(&given).unwrap();
                policy_and_cpus()
            })
            .join()
            .unwrap();
            ((process_cpus, first), pinned, background)
        })
        .join()
        .unwrap();
        let (process_cpus, first) = process_cpus;
        assert_eq!(pinned, first.to_string(), "the starting thread is on one CPU");
        assert_eq!(background, (SCHED_IDLE, process_cpus));
        // A node given some of its container's CPUs keeps its background threads on them: here
        // the last of the process's, from a thread free to run on all of them.
        let last: usize = policy_and_cpus().1.rsplit(['-', ',']).next().unwrap().parse().unwrap();
        let narrow = std::thread::spawn(move || {
            background_thread(&Cpus::of(&[last])).unwrap();
            policy_and_cpus()
        })
        .join()
        .unwrap();
        assert_eq!(narrow, (SCHED_IDLE, last.to_string()));
        assert_eq!(Cpus::of(&[0, 65, 1 << 20]).0[..2], [1, 2]);
    }

    #[test]
    fn a_thread_freed_to_run_on_cpus_keeps_its_policy() {
        // 012 FR-041. A thread started by one pinned to a CPU, as a shard is, runs on the CPUs
        // it is given and keeps the default policy.
        let (given_cpus, pinned, freed) = std::thread::spawn(|| {
            let given_cpus = policy_and_cpus().1;
            let given = Cpus::of_this_thread().unwrap();
            let first: usize = given_cpus.split(['-', ',']).next().unwrap().parse().unwrap();
            background_thread(&Cpus::of(&[first])).unwrap();
            let pinned = policy_and_cpus();
            let freed = std::thread::spawn(move || {
                let inherited = policy_and_cpus().1;
                run_on(&given).unwrap();
                (inherited, policy_and_cpus().1)
            })
            .join()
            .unwrap();
            ((given_cpus, first), pinned, freed)
        })
        .join()
        .unwrap();
        let (given_cpus, first) = given_cpus;
        assert_eq!(pinned, (SCHED_IDLE, first.to_string()));
        assert_eq!(freed, (first.to_string(), given_cpus));
        let own_policy = std::thread::spawn(|| {
            run_on(&Cpus::of_this_thread().unwrap()).unwrap();
            policy_and_cpus().0
        })
        .join()
        .unwrap();
        assert_eq!(own_policy, 0, "the default policy");
    }

    #[test]
    fn a_blocked_thread_starts_threads_that_block_too() {
        let inherited = std::thread::spawn(|| {
            block_stop_signals().unwrap();
            assert!(blocks(Stop::Interrupt) && blocks(Stop::Terminate));
            let child = std::thread::spawn(|| blocks(Stop::Terminate)).join().unwrap();
            unblock_stop_signals().unwrap();
            (child, blocks(Stop::Terminate))
        })
        .join()
        .unwrap();
        assert_eq!(inherited, (true, false));
    }

    #[test]
    fn a_stop_signal_ends_a_process_that_does_not_handle_it() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        send_stop(child.id(), Stop::Terminate).unwrap();
        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(SIGTERM));
    }

    #[test]
    fn stop_signals_go_only_to_processes() {
        assert_eq!(send_stop(0, Stop::Interrupt).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        let too_big = u32::MAX;
        assert_eq!(
            send_stop(too_big, Stop::Terminate).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        // A process that does not exist (the highest pid Linux gives is below 2^22).
        assert!(send_stop(1 << 22, Stop::Terminate).is_err());
        assert_eq!(Stop::Interrupt.number(), 2);
        assert_eq!(Stop::Terminate.number(), 15);
    }
}
