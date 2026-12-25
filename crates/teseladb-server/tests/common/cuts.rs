//! A path to a node that cuts connections: what a network that fails halfway does to a node that enrolls.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Where a connection is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// As soon as it is open.
    AtOnce,
    /// When the node answers the request, whose answer does not arrive.
    Answer,
}

/// Least bytes of the answer to an enrollment, which carries two certificates: what the node sends between its handshake
/// and that answer, its `Hello` and its session tickets, takes less.
const ANSWER: usize = 900;

/// The path: its address, and how many connections it has cut.
pub struct Path {
    /// Where it listens.
    pub at: SocketAddr,
    cut: Arc<AtomicUsize>,
}

impl Path {
    /// A path to `to` that cuts its first connections as `cuts` says, in turn, and lets the others through.
    pub fn to(to: SocketAddr, cuts: Vec<Cut>) -> Path {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let cut = Arc::new(AtomicUsize::new(0));
        let made = cut.clone();
        std::thread::spawn(move || {
            let mut cuts = cuts.into_iter();
            for client in listener.incoming().flatten() {
                let (how, made) = (cuts.next(), made.clone());
                std::thread::spawn(move || pass(client, to, how, &made));
            }
        });
        Path { at, cut }
    }

    /// How many connections it has cut.
    pub fn made(&self) -> usize {
        self.cut.load(Ordering::SeqCst)
    }
}

/// Carries a connection, cut as `how` says.
fn pass(client: TcpStream, to: SocketAddr, how: Option<Cut>, made: &AtomicUsize) {
    if how == Some(Cut::AtOnce) {
        made.fetch_add(1, Ordering::SeqCst);
        return;
    }
    let Ok(server) = TcpStream::connect(to) else { return };
    // The handshake of the node ends when the client writes for the second time.
    let greeted = Arc::new(AtomicBool::new(false));
    let (from, into, seen) =
        (client.try_clone().unwrap(), server.try_clone().unwrap(), greeted.clone());
    let up = std::thread::spawn(move || {
        let mut writes = 0;
        copy(from, into, |_| {
            writes += 1;
            seen.store(writes > 1, Ordering::SeqCst);
            true
        });
    });
    let mut after = 0;
    let whole = copy(server, client, |n| {
        if greeted.load(Ordering::SeqCst) {
            after += n;
        }
        how != Some(Cut::Answer) || after < ANSWER
    });
    if !whole {
        made.fetch_add(1, Ordering::SeqCst);
    }
    let _ = up.join();
}

/// Copies until the end, or until `go_on` says no to the bytes just read, which stay behind: then both sides close.
/// Whether it got to the end.
fn copy(mut from: TcpStream, mut into: TcpStream, mut go_on: impl FnMut(usize) -> bool) -> bool {
    let mut chunk = [0; 16 << 10];
    let whole = loop {
        match from.read(&mut chunk) {
            Ok(0) | Err(_) => break true,
            Ok(n) if !go_on(n) => break false,
            Ok(n) if into.write_all(&chunk[..n]).is_err() => break true,
            Ok(_) => {}
        }
    };
    let _ = from.shutdown(Shutdown::Both);
    let _ = into.shutdown(Shutdown::Both);
    whole
}
