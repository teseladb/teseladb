//! The `main` of the tests whose nodes run in processes of their own (D4: one process per node).
//! Their binary has `harness = false` in `Cargo.toml`, as `cluster_local`: started with
//! [`NODE_PROCESS`] it is one node, made by one of the file's recipes
//! ([`teseladb_server::procs::run_node_process`]); otherwise it runs the file's tests as the
//! standard harness does (name filters, `--exact`, `--skip`, `--list`, `--test-threads`), each in
//! a thread of its own.
//!
//! A file declares it with `#[path = "common/procs.rs"] mod procs;`, and starts its nodes with
//! `teseladb_server::procs::start_self`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use teseladb_server::node::NodeConfig;
use teseladb_server::procs::{NODE_PROCESS, NodeArgs};

/// A test: its name and its function.
pub type Test = (&'static str, fn());
/// A node configuration a test's processes take by name.
pub type Recipe = (&'static str, fn(&NodeArgs) -> NodeConfig);

/// The longest a test may run, its node's stop included: past it the test fails with its name, instead of keeping the
/// gate waiting with no output.
const TEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1_200);
/// How often a running test is looked at.
const LOOK: std::time::Duration = std::time::Duration::from_millis(100);

/// Options of the standard harness that take a value.
const VALUE_OPTIONS: &[&str] =
    &["--test-threads", "--skip", "--format", "--color", "--logfile", "-Z", "--shuffle-seed"];

/// Runs this binary as a node process or as the tests of `tests`.
pub fn main(tests: &[Test], recipes: &[Recipe]) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(NODE_PROCESS) {
        let rest = &args[1..];
        let name = rest.first().map_or("", String::as_str);
        let Some((_, recipe)) = recipes.iter().find(|(n, _)| *n == name) else {
            println!("error usage no recipe `{name}`");
            std::process::exit(2);
        };
        std::process::exit(teseladb_server::procs::run_node_process(rest, recipe));
    }
    let mut filters = Vec::new();
    let mut skips = Vec::new();
    let (mut exact, mut list, mut ignored_only) = (false, false, false);
    let mut threads = thread::available_parallelism().map_or(1, usize::from);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (a.as_str(), None),
        };
        match flag {
            "--exact" => exact = true,
            "--list" => list = true,
            "--ignored" => ignored_only = true,
            f if VALUE_OPTIONS.contains(&f) => {
                let value = inline.or_else(|| it.next().cloned()).unwrap_or_default();
                match f {
                    "--test-threads" => threads = value.parse().unwrap_or(threads).max(1),
                    "--skip" => skips.push(value),
                    _ => {}
                }
            }
            f if f.starts_with('-') => {}
            name => filters.push(name.to_owned()),
        }
    }
    let matches = |name: &str| {
        let taken = filters.is_empty()
            || filters.iter().any(|f| if exact { name == f } else { name.contains(f.as_str()) });
        taken && !skips.iter().any(|s| name.contains(s.as_str()))
    };
    // None of these tests is ignored.
    let chosen: Vec<Test> = if ignored_only {
        Vec::new()
    } else {
        tests.iter().copied().filter(|(n, _)| matches(n)).collect()
    };
    if list {
        chosen.iter().for_each(|(n, _)| println!("{n}: test"));
        return;
    }
    println!("\nrunning {} tests", chosen.len());
    // One test runs here; several run each in a process of its own (this binary with `--exact`
    // and its name), since a test may start a node in this process and a process has one engine
    // at a time (D4).
    let alone = chosen.len() == 1;
    let queue = Arc::new(Mutex::new(chosen.iter().copied().collect::<VecDeque<Test>>()));
    let failed = Arc::new(Mutex::new(Vec::new()));
    let workers: Vec<_> = (0..threads.min(chosen.len().max(1)))
        .map(|_| {
            let (queue, failed) = (queue.clone(), failed.clone());
            thread::spawn(move || {
                while let Some((name, f)) =
                    queue.lock().unwrap_or_else(PoisonError::into_inner).pop_front()
                {
                    let ok = if alone { in_a_thread(name, f) } else { in_a_process(name) };
                    println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
                    if !ok {
                        failed.lock().unwrap_or_else(PoisonError::into_inner).push(name);
                    }
                }
            })
        })
        .collect();
    workers.into_iter().for_each(|w| w.join().expect("a worker"));
    let failed = failed.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let passed = chosen.len() - failed.len();
    if failed.is_empty() {
        println!("\ntest result: ok. {passed} passed; 0 failed; 0 ignored\n");
        return;
    }
    println!("\nfailures:");
    failed.iter().for_each(|n| println!("    {n}"));
    println!("\ntest result: FAILED. {passed} passed; {} failed; 0 ignored\n", failed.len());
    std::process::exit(101);
}

/// What the kernel says of each thread of process `pid`, for a test that never ended: its name, its state (`R`
/// running, `S` sleeping…), where it sleeps (`wchan`), its system call (`syscall`: its number and arguments, or
/// `running`) read twice 200 ms apart (a thread that runs without a system call between them spins), and its CPU
/// time. No user stack: a thread's stack is read only from inside it (a signal its engine threads block), which this
/// harness does not do; `perf top -t <tid>` or a debugger reads it.
fn threads_of(pid: u32) -> String {
    let read = |tid: &str, what: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/task/{tid}/{what}"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return format!("the threads of {pid} do not read");
    };
    let tids: Vec<String> =
        tasks.flatten().map(|t| t.file_name().to_string_lossy().into_owned()).collect();
    let first: Vec<String> = tids.iter().map(|t| read(t, "syscall")).collect();
    thread::sleep(std::time::Duration::from_millis(200));
    let mut out = format!("threads of process {pid}:\n");
    for (tid, before) in tids.iter().zip(first) {
        // `stat`: pid (comm) state ... utime stime: the fields after the name's closing parenthesis.
        let stat = read(tid, "stat");
        let rest: Vec<&str> =
            stat.rsplit_once(')').map_or(Vec::new(), |(_, r)| r.split_whitespace().collect());
        let state = rest.first().copied().unwrap_or("?");
        let (utime, stime) =
            (rest.get(11).copied().unwrap_or("?"), rest.get(12).copied().unwrap_or("?"));
        out.push_str(&format!(
            "  {tid} {:<16} state {state} wchan {:<24} utime {utime} stime {stime} syscall [{before}] then [{}]\n",
            read(tid, "comm"),
            read(tid, "wchan"),
            read(tid, "syscall"),
        ));
    }
    out
}

/// Runs test `f` in a thread of this process; whether it passed. A test still running after [`TEST_DEADLINE`] ends
/// the process with its name: a thread cannot be stopped, and the process is the test's alone.
fn in_a_thread(name: &str, f: fn()) -> bool {
    let test = thread::Builder::new().name(name.to_owned()).spawn(f).expect("a test thread");
    let end = std::time::Instant::now() + TEST_DEADLINE;
    while !test.is_finished() {
        if std::time::Instant::now() >= end {
            println!("test {name} ... FAILED: still running after {TEST_DEADLINE:?}");
            eprintln!("{}", threads_of(std::process::id()));
            std::process::exit(101);
        }
        thread::sleep(LOOK);
    }
    test.join().is_ok()
}

/// Runs test `name` alone in a process of its own, this binary with its name; whether it passed. A process still
/// running after [`TEST_DEADLINE`] is killed and the test failed.
fn in_a_process(name: &str) -> bool {
    let exe = std::env::current_exe().expect("the test binary");
    let Ok(mut child) = std::process::Command::new(exe).args(["--exact", name]).spawn() else {
        return false;
    };
    let end = std::time::Instant::now() + TEST_DEADLINE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < end => thread::sleep(LOOK),
            Ok(None) => {
                println!("test {name} ... killed: still running after {TEST_DEADLINE:?}");
                eprintln!("{}", threads_of(child.id()));
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            Err(_) => return false,
        }
    }
}
