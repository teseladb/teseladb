//! A node for the clients of the relational layer over the ranges in memory, to run against it the files of the battery
//! with `scripts/rel-regress.sh` (032 T015) and the cases of several sessions with the tester of the reference (033 T016):
//! `cargo run -p teseladb-rel-node -- <port> [<setting>=<value> ...]`, where the settings are those of the start, such as
//! `shared_preload_libraries`.
//!
//! The ranges are of the main thread, and each connection of a thread with a core of its own, as if every one came to
//! another core of a server. Everything runs by the clock of the ranges, which goes on at least as the real one does.
#![forbid(unsafe_code)]

#[path = "../../../crates/teseladb-rel-txn/tests/cluster/mod.rs"]
mod cluster;
mod crew;
mod files;
mod peers;
mod remote;
#[cfg(test)]
mod tests;
mod wire;

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock};

use crew::Boxes;
use peers::Crew;
use remote::Line;

/// A thread that serves connections.
struct Worker {
    streams: Sender<TcpStream>,
    busy: Arc<AtomicBool>,
}

impl Worker {
    fn start(
        line: &Line,
        (crew, boxes): (&Crew, &Boxes),
        number: u64,
        ready: impl FnOnce() + Send + 'static,
    ) -> Worker {
        let (streams, streams_in) = channel();
        let busy = Arc::new(AtomicBool::new(false));
        let (line, crew, his) = (line.clone(), crew.clone(), busy.clone());
        let boxes = boxes.clone();
        let run = move || {
            let desk = wire::Desk::of_clients(line, crew, number, boxes);
            ready();
            wire::serve(&desk, &streams_in, &his);
        };
        std::thread::Builder::new().stack_size(wire::STACK).spawn(run).expect("a thread");
        Worker { streams, busy }
    }
}

fn main() -> ExitCode {
    let port = std::env::args().nth(1).and_then(|p| p.parse().ok()).expect("the number of a port");
    match open(port) {
        Ok((socket, _)) => serve_all(socket, || eprintln!("ready")),
        Err(e) => {
            eprintln!("port {port}: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// Opens a port of this machine, before anything that would go on without it; 0 is any that is free. It gives its address.
fn open(port: u16) -> io::Result<(TcpListener, SocketAddr)> {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    socket.set_nonblocking(true)?;
    let address = socket.local_addr()?;
    Ok((socket, address))
}

/// Serves whoever comes to a port, for ever. Those that come before there are catalogs wait for them, and `ready` is called
/// when they are there.
fn serve_all(socket: TcpListener, ready: impl FnOnce() + Send + 'static) {
    let (events, events_in) = channel();
    let line = Line { events, wall: Arc::default(), ended: Arc::default() };
    let crew = Crew::new(line.ended.clone());
    let boxes = Boxes::new(line.clone(), crew.clone());
    let listener: Arc<OnceLock<TcpListener>> = Arc::default();
    let opened = listener.clone();
    let (counts, clock) = (crew.sessions.clone(), line.clone());
    let first = Worker::start(&line, (&crew, &boxes), 0, move || {
        peers::lock(&counts).stats.start(wire::moment(&clock));
        opened.set(socket).expect("it opens once");
        ready();
    });
    let mut workers = vec![first];
    let wall = line.wall.clone();
    remote::run(&events_in, &wall, || {
        let Some(Ok((mut stream, _))) = listener.get().map(TcpListener::accept) else { return };
        for worker in &workers {
            if worker.busy.swap(true, Ordering::AcqRel) {
                continue;
            }
            match worker.streams.send(stream) {
                Ok(()) => return,
                // Its thread broke: it stays busy.
                Err(e) => stream = e.0,
            }
        }
        let worker = Worker::start(&line, (&crew, &boxes), workers.len() as u64, || ());
        worker.busy.store(true, Ordering::Release);
        worker.streams.send(stream).expect("it has just started");
        workers.push(worker);
    });
}
