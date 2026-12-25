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
mod files;
mod peers;
mod remote;
#[cfg(test)]
mod tests;
mod wire;

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock};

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
        crew: &Crew,
        number: u64,
        ready: impl FnOnce() + Send + 'static,
    ) -> Worker {
        let (streams, streams_in) = channel();
        let busy = Arc::new(AtomicBool::new(false));
        let (line, crew, his) = (line.clone(), crew.clone(), busy.clone());
        let run = move || wire::work(line, crew, number, &streams_in, &his, ready);
        std::thread::Builder::new().stack_size(wire::STACK).spawn(run).expect("a thread");
        Worker { streams, busy }
    }
}

fn main() {
    let port = std::env::args().nth(1).and_then(|p| p.parse().ok()).expect("the number of a port");
    serve_all(port, |_| eprintln!("ready"));
}

/// Serves whoever comes to a port, for ever; 0 is any that is free. `ready` is told which one it is.
fn serve_all(port: u16, ready: impl FnOnce(SocketAddr) + Send + 'static) {
    let (events, events_in) = channel();
    let line = Line { events, wall: Arc::new(AtomicU64::new(0)) };
    let crew = Crew::new();
    let listener: Arc<OnceLock<TcpListener>> = Arc::default();
    let opened = listener.clone();
    let first = Worker::start(&line, &crew, 0, move || {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("the port");
        socket.set_nonblocking(true).expect("a socket that does not wait");
        let address = socket.local_addr().expect("the address of the port");
        opened.set(socket).expect("it opens once");
        ready(address);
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
        let worker = Worker::start(&line, &crew, workers.len() as u64, || ());
        worker.busy.store(true, Ordering::Release);
        worker.streams.send(stream).expect("it has just started");
        workers.push(worker);
    });
}
