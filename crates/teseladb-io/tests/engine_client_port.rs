//! The pieces of the clients' port on the engine (023 FR-018, FR-019, T048): answers that wake
//! the engine thread waiting for them from another shard, waits and pauses that park an engine
//! thread and let the shard run, the shard's pool of stacks, and a port whose connections are
//! tasks of the shards: their sessions answer, a session that refuses closes its connection, a
//! client that does not read its answers stops being read, and a stopped port closes them all.

#![cfg(target_os = "linux")]

use std::cell::Cell;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::ExceptionPtr;
use teseladb::engine::core::shard_id::this_shard_id;
use teseladb::engine::core::sleep::sleep_steady;
use teseladb::engine::core::smp::Smp;
use teseladb_io::engine::answer::{self, RecvTimeoutError};
use teseladb_io::engine::client_port::{
    Carried, ConnInfo, PAUSE_AT, Service, Session, moved_total, start_port,
};
use teseladb_io::engine::tls_stream::Sniff;
use teseladb_io::engine::{stacks, wait};

const T: Duration = Duration::from_secs(10);

/// Runs `f` on a thread of its own (a client: it blocks) and waits for its result in an engine
/// thread.
fn on_a_thread<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    let (tx, rx) = answer::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(60)).expect("the client's thread")
}

/// Another shard than this one, when there is one.
fn other_shard() -> u32 {
    (this_shard_id() + 1) % Smp::count().max(1)
}

// An engine thread waits for an answer that another shard sends: it wakes with it.
teseladb::engine_test_case!(an_answer_from_another_shard_wakes_the_engine_thread, {
    make_coroutine(async move {
        let (tx, rx) = answer::channel::<u32>();
        stacks::run(Box::new(move || {
            let shard = other_shard();
            assert!(wait::post(
                shard,
                Box::new(move || {
                    let _ = tx.send(7);
                })
            ));
            assert_eq!(rx.recv_timeout(T), Ok(7));
            // Its sender went with the closure: the channel is closed.
            assert_eq!(rx.recv_timeout(T), Err(RecvTimeoutError::Disconnected));
        }))
        .await
    })
});

// A wait with a deadline ends at it inside an engine thread, and a pause lets the shard's other
// tasks run meanwhile.
teseladb::engine_test_case!(waits_park_the_engine_thread_and_the_shard_runs, {
    make_coroutine(async move {
        let ticks = Rc::new(Cell::new(0u32));
        let counting = Rc::clone(&ticks);
        let done = Rc::new(Cell::new(false));
        let stop = Rc::clone(&done);
        drop(make_coroutine(async move {
            while !stop.get() {
                sleep_steady(Duration::from_millis(5)).await?;
                counting.set(counting.get() + 1);
            }
            Ok::<(), ExceptionPtr>(())
        }));
        let seen = Rc::clone(&ticks);
        stacks::run(Box::new(move || {
            assert!(wait::in_engine_thread());
            let (_tx, rx) = answer::channel::<u8>();
            let start = Instant::now();
            assert_eq!(rx.recv_timeout(Duration::from_millis(30)), Err(RecvTimeoutError::Timeout));
            assert!(start.elapsed() >= Duration::from_millis(30));
            let before = seen.get();
            wait::sleep(Duration::from_millis(100));
            assert!(seen.get() >= before + 5, "the shard ran while the thread slept");
        }))
        .await?;
        done.set(true);
        Ok(())
    })
});

// A shard keeps a stack for the next job, and frees its idle ones when asked.
teseladb::engine_test_case!(the_shard_keeps_its_stacks_for_the_next_jobs, {
    make_coroutine(async move {
        stacks::close_here();
        assert_eq!(stacks::threads_here(), 0);
        let ran = Rc::new(Cell::new(0));
        for _ in 0..3 {
            let r = Rc::clone(&ran);
            stacks::run(Box::new(move || r.set(r.get() + 1))).await?;
        }
        assert_eq!(ran.get(), 3);
        assert_eq!(stacks::threads_here(), 1, "one stack served the three jobs");
        // A job that panics fails its future; its stack goes back all the same.
        assert!(stacks::run(Box::new(|| panic!("a command panics"))).await.is_err());
        stacks::close_here();
        assert_eq!(stacks::threads_here(), 0);
        Ok(())
    })
});

/// A session that answers each line `n` (padded with spaces) with `n` bytes, and closes on `bye`.
#[derive(Default)]
struct Lengths {
    input: Vec<u8>,
    out: Vec<u8>,
    ended: Option<Arc<AtomicUsize>>,
}

impl Session for Lengths {
    fn receive(&mut self, bytes: &[u8]) {
        self.input.extend_from_slice(bytes);
    }

    fn has_work(&self, _now: Instant) -> bool {
        self.input.contains(&b'\n')
    }

    fn run(&mut self, _now: Instant) -> bool {
        // It runs in an engine thread, where a wait parks.
        assert!(wait::in_engine_thread());
        while let Some(at) = self.input.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.input.drain(..=at).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
            if text == "bye" {
                return false;
            }
            let n: usize = text.trim().parse().unwrap_or(0);
            self.out.extend(std::iter::repeat_n(b'a', n));
        }
        true
    }

    fn take_out(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.out);
    }

    fn deadline(&self) -> Option<Instant> {
        None
    }

    fn must_close(&mut self) -> bool {
        false
    }

    fn end(self: Box<Self>) {
        if let Some(e) = &self.ended {
            e.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Opens a [`Lengths`] session for the first `max` connections it sees.
struct Port {
    opened: AtomicUsize,
    max: usize,
    ended: Arc<AtomicUsize>,
}

impl Service for Port {
    fn sniff(&self) -> Sniff {
        Sniff::Plain
    }

    fn open(&self, info: ConnInfo) -> Option<Box<dyn Session>> {
        assert!(!info.tls && info.peer.is_some() && info.local.is_some());
        if self.opened.fetch_add(1, Ordering::AcqRel) >= self.max {
            return None;
        }
        Some(Box::new(Lengths { ended: Some(Arc::clone(&self.ended)), ..Lengths::default() }))
    }
}

fn read_n(s: &mut TcpStream, n: usize) -> bool {
    let mut buf = vec![0u8; n];
    s.read_exact(&mut buf).is_ok() && buf.iter().all(|b| *b == b'a')
}

// A port on every shard: its connections are answered by their sessions; past what the service
// opens a connection closes; a session that ends closes its connection; a client that does not
// read stops being read past 4 MiB of answers and is read again once it reads; the port's stop
// closes what is open.
teseladb::engine_test_case!(a_port_serves_its_connections_as_tasks_of_the_shards, {
    make_coroutine(async move {
        stacks::run(Box::new(|| {
            let ended = Arc::new(AtomicUsize::new(0));
            let service: Arc<dyn Service> =
                Arc::new(Port { opened: AtomicUsize::new(0), max: 3, ended: Arc::clone(&ended) });
            let at = SocketAddr::from(([127, 0, 0, 1], 0));
            let port = start_port(&[at], service).expect("the port");
            assert_eq!(port.shards(), Smp::count());
            let to = port.addrs()[0];
            let served = on_a_thread(move || {
                let mut a = TcpStream::connect(to).unwrap();
                a.set_read_timeout(Some(T)).unwrap();
                a.write_all(b"5\n3\n").unwrap();
                assert!(read_n(&mut a, 8));
                // A session that ends closes its connection.
                let mut b = TcpStream::connect(to).unwrap();
                b.set_read_timeout(Some(T)).unwrap();
                b.write_all(b"bye\n").unwrap();
                let mut one = [0u8; 1];
                assert!(matches!(b.read(&mut one), Ok(0) | Err(_)));
                // Answers not read: 512 requests of 64 KiB ask for 128 KiB each. Past 4 MiB of
                // answers held the port stops reading, so the requests fill the socket's buffers
                // and the client's writes block; once it reads, every byte arrives.
                let mut c = TcpStream::connect(to).unwrap();
                c.set_read_timeout(Some(T)).unwrap();
                c.set_nonblocking(true).unwrap();
                let ask = format!("{:<65535}\n", 128 << 10).repeat(512);
                let mut at = 0;
                let mut blocked = false;
                while at < ask.len() {
                    match c.write(&ask.as_bytes()[at..]) {
                        Ok(n) => at += n,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            blocked = true;
                            break;
                        }
                        Err(e) => panic!("{e}"),
                    }
                }
                c.set_nonblocking(false).unwrap();
                let rest = ask.as_bytes()[at..].to_vec();
                let mut w = c.try_clone().unwrap();
                let writer = std::thread::spawn(move || w.write_all(&rest).unwrap());
                assert!(read_n(&mut c, 512 * (128 << 10)), "every answer arrives");
                writer.join().unwrap();
                // Past what the service opens, a connection closes at once.
                let mut d = TcpStream::connect(to).unwrap();
                d.set_read_timeout(Some(T)).unwrap();
                d.write_all(b"1\n").unwrap();
                assert!(matches!(d.read(&mut one), Ok(0) | Err(_)));
                (a, c, blocked)
            });
            let (mut a, mut c, blocked) = served;
            assert!(blocked, "the port stopped reading a client that does not read");
            const { assert!(PAUSE_AT < 512 * (128 << 10)) };
            assert!(port.open_by_shard().iter().sum::<usize>() >= 2);
            port.stop();
            let closed = on_a_thread(move || {
                let mut one = [0u8; 1];
                let a_closed = matches!(a.read(&mut one), Ok(0) | Err(_));
                let c_closed = matches!(c.read(&mut one), Ok(0) | Err(_));
                a_closed && c_closed
            });
            assert!(closed, "the stop closes the open connections");
            let until = Instant::now() + T;
            while ended.load(Ordering::Acquire) < 3 && Instant::now() < until {
                wait::sleep(Duration::from_millis(5));
            }
            assert_eq!(ended.load(Ordering::Acquire), 3, "every session ended");
        }))
        .await
    })
});

/// A session that answers `hi` with `h`, as a client that only greets does every few seconds,
/// `where` with the shard that serves it, and a number `n` with `n` bytes. It starts to work
/// with its first line that is not a greeting, and can go on on another shard.
#[derive(Default)]
struct Greets {
    input: Vec<u8>,
    out: Vec<u8>,
}

impl Greets {
    fn first_line(&self) -> Option<&[u8]> {
        self.input.iter().position(|b| *b == b'\n').map(|at| &self.input[..at])
    }
}

impl Session for Greets {
    fn receive(&mut self, bytes: &[u8]) {
        self.input.extend_from_slice(bytes);
    }

    fn has_work(&self, _now: Instant) -> bool {
        self.input.contains(&b'\n')
    }

    fn run(&mut self, _now: Instant) -> bool {
        while let Some(at) = self.input.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.input.drain(..=at).collect();
            match &line[..line.len() - 1] {
                b"hi" => self.out.push(b'h'),
                b"where" => self.out.extend_from_slice(format!("{}\n", this_shard_id()).as_bytes()),
                n => {
                    let n: usize = String::from_utf8_lossy(n).trim().parse().unwrap_or(0);
                    self.out.extend(std::iter::repeat_n(b'a', n));
                }
            }
        }
        true
    }

    fn take_out(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.out);
    }

    fn deadline(&self) -> Option<Instant> {
        None
    }

    fn must_close(&mut self) -> bool {
        false
    }

    fn starts_work(&self) -> bool {
        self.first_line().is_some_and(|line| line != b"hi")
    }

    fn carry(&mut self) -> Option<Box<dyn Carried>> {
        Some(Box::new(GreetsOnItsWay { input: std::mem::take(&mut self.input) }))
    }

    fn end(self: Box<Self>) {}
}

/// A [`Greets`] session between two shards: what arrived and it did not run.
struct GreetsOnItsWay {
    input: Vec<u8>,
}

impl Carried for GreetsOnItsWay {
    fn resume(self: Box<Self>) -> Box<dyn Session> {
        Box::new(Greets { input: self.input, out: Vec::new() })
    }
}

/// Opens a [`Greets`] session for every connection.
struct Greeters;

impl Service for Greeters {
    fn sniff(&self) -> Sniff {
        Sniff::Plain
    }

    fn open(&self, _info: ConnInfo) -> Option<Box<dyn Session>> {
        Some(Box::<Greets>::default())
    }
}

/// Reads a line that says a shard.
fn read_shard(s: &mut TcpStream) -> u32 {
    let mut line = Vec::new();
    let mut one = [0u8; 1];
    while s.read_exact(&mut one).is_ok() && one[0] != b'\n' {
        line.push(one[0]);
    }
    String::from_utf8_lossy(&line).parse().expect("a shard")
}

// A connection gets its shard when it starts to work (023 FR-054). The port takes four
// connections for each shard, one after another, so that the engine gives each shard four; the
// ones the engine gives to the first half of the shards work and the rest only greet. Placed
// when the port took them, the working ones would all be on half of the shards, four on each.
// They end with two on every shard, each answered in order by the shard it went to, and
// stay there. A session that cannot leave its shard counts where it is.
teseladb::engine_test_case!(a_connection_is_placed_when_it_starts_to_work, {
    make_coroutine(async move {
        stacks::run(Box::new(|| {
            let shards = Smp::count();
            assert!(shards >= 2, "the test needs two shards");
            let service: Arc<dyn Service> = Arc::new(Greeters);
            let port = start_port(&[at_any()], service).expect("the port");
            assert!(port.working_by_shard().iter().all(|w| *w == 0), "nobody works yet");
            let moved_before = moved_total();
            let to = port.addrs()[0];
            let n = shards as usize;
            let clients = on_a_thread(move || {
                let mut working = Vec::new();
                let mut greeting = Vec::new();
                for k in 0..4 * n {
                    let mut c = TcpStream::connect(to).unwrap();
                    c.set_read_timeout(Some(T)).unwrap();
                    c.write_all(b"hi\n").unwrap();
                    let mut one = [0u8; 1];
                    c.read_exact(&mut one).unwrap();
                    assert_eq!(one[0], b'h');
                    if k % n < n / 2 {
                        working.push(c);
                    } else {
                        greeting.push(c);
                    }
                }
                // Each working connection asks for three bytes and where it is in one write:
                // both wait for the shard it goes to, which answers them in order.
                let mut places = Vec::new();
                for c in &mut working {
                    c.write_all(b"3\nwhere\n").unwrap();
                    assert!(read_n(c, 3));
                    places.push(read_shard(c));
                }
                // It stays where it was placed.
                for (c, shard) in working.iter_mut().zip(&places) {
                    c.write_all(b"where\n").unwrap();
                    assert_eq!(read_shard(c), *shard);
                }
                // The ones that only greet go on greeting.
                for c in &mut greeting {
                    c.write_all(b"hi\n").unwrap();
                    let mut one = [0u8; 1];
                    c.read_exact(&mut one).unwrap();
                }
                (working, greeting, places)
            });
            let (working, greeting, places) = clients;
            let per_shard: Vec<usize> =
                (0..shards).map(|s| places.iter().filter(|p| **p == s).count()).collect();
            assert!(per_shard.iter().all(|w| *w == 2), "two on each shard: {per_shard:?}");
            assert_eq!(port.working_by_shard(), vec![2; n]);
            assert!(moved_total() > moved_before, "some left the shard that took them");
            assert_eq!(port.open_by_shard().iter().sum::<usize>(), 4 * n);
            drop((working, greeting));
            port.stop();
            assert!(port.working_by_shard().iter().all(|w| *w == 0), "they all ended");

            // A session that cannot be packed stays on the shard that took it, and counts there.
            let ended = Arc::new(AtomicUsize::new(0));
            let service: Arc<dyn Service> =
                Arc::new(Port { opened: AtomicUsize::new(0), max: 8, ended: Arc::clone(&ended) });
            let port = start_port(&[at_any()], service).expect("the port");
            let to = port.addrs()[0];
            let moved_before = moved_total();
            let clients = on_a_thread(move || {
                let mut clients = Vec::new();
                for _ in 0..2 {
                    let mut c = TcpStream::connect(to).unwrap();
                    c.set_read_timeout(Some(T)).unwrap();
                    c.write_all(b"2\n").unwrap();
                    assert!(read_n(&mut c, 2));
                    clients.push(c);
                }
                clients
            });
            assert_eq!(port.working_by_shard().iter().sum::<u32>(), 2);
            assert_eq!(moved_total(), moved_before, "none left");
            drop(clients);
            port.stop();
            assert!(port.working_by_shard().iter().all(|w| *w == 0));
        }))
        .await
    })
});

/// The loopback address with a port the system chooses.
fn at_any() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}
