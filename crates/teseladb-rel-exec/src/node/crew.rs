//! Workers for the tests: each is a thread with its own session, and what goes between them goes through channels.

pub(super) use threads::Crew;

#[cfg(test)]
mod threads {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use teseladb_rel_core::{Session, SqlError, SqlResult};
    use teseladb_rel_nodes::exchange::{Arrival, Carrier, PeerArrival, Port, Team};
    use teseladb_rel_testkit::Kit;

    use crate::run_fragment;

    /// What the workers do and what was seen of them.
    #[derive(Clone)]
    pub struct Crew {
        make: fn() -> Kit,
        /// How many there are free.
        free: usize,
        /// The bytes of a worker nobody has read, now and at most.
        most: Arc<AtomicI64>,
        failed: Arc<AtomicUsize>,
        launches: Arc<AtomicUsize>,
        /// The nodes the workers were asked for in, each time.
        asked: Arc<Mutex<Vec<Vec<Option<u64>>>>>,
        /// The nodes they are in, when it is not where they were asked for.
        moved: Option<Vec<u64>>,
    }

    #[derive(Default)]
    pub struct Hired(Option<Crew>);

    struct Threads {
        size: usize,
        nodes: Vec<u64>,
        crew: Crew,
        arrivals: (Sender<Arrival>, Receiver<Arrival>),
        workers: Vec<Sender<News>>,
        threads: Vec<JoinHandle<()>>,
    }

    /// Something for a worker.
    enum News {
        Granted(u64),
        /// No more rows are wanted.
        Stop,
        Cancel,
        Peer(PeerArrival),
    }

    struct Line {
        number: usize,
        out: Sender<Arrival>,
        news: Receiver<News>,
        peers: Vec<Sender<News>>,
        /// What the others sent and it did not read.
        from_peers: VecDeque<PeerArrival>,
        unread: i64,
        /// The bytes read that the worker does not know of yet.
        read: u64,
        stopped: bool,
        is_cancelled: bool,
        most: Arc<AtomicI64>,
    }

    fn cancelled() -> SqlError {
        SqlError::internal("cancelled")
    }

    impl Port for Line {
        fn send(&mut self, _: &mut Session, frame: Vec<u8>) -> SqlResult<()> {
            // A cancelled worker cannot send its error either.
            self.look(false)?;
            self.unread += frame.len() as i64;
            self.most.fetch_max(self.unread, Relaxed);
            self.out.send(Arrival::Frame(self.number, frame)).map_err(|_| cancelled())
        }

        fn granted(&mut self, _: &mut Session, wait: bool) -> SqlResult<Option<u64>> {
            self.look(false)?;
            while wait && self.read == 0 && !self.stopped {
                self.look(true)?;
            }
            Ok((!self.stopped).then(|| std::mem::take(&mut self.read)))
        }

        fn send_to(&mut self, _: &mut Session, worker: usize, frame: Vec<u8>) -> SqlResult<()> {
            assert_ne!(worker, self.number);
            self.tell(worker, PeerArrival::Frame(self.number, frame));
            Ok(())
        }

        fn receive(&mut self, _: &mut Session, wait: bool) -> SqlResult<PeerArrival> {
            self.look(false)?;
            while wait && self.from_peers.is_empty() && !self.stopped {
                self.look(true)?;
            }
            Ok(self.from_peers.pop_front().unwrap_or(PeerArrival::Nothing))
        }

        fn grant(&mut self, _: &mut Session, worker: usize, bytes: u64) -> SqlResult<()> {
            self.tell(worker, PeerArrival::Granted(self.number, bytes));
            Ok(())
        }
    }

    impl Line {
        fn tell(&self, worker: usize, what: PeerArrival) {
            // One that ended reads nothing.
            let _ = self.peers[worker].send(News::Peer(what));
        }

        /// Takes all there is, and with `wait` waits for the first.
        fn look(&mut self, wait: bool) -> SqlResult<()> {
            if self.is_cancelled {
                return Err(cancelled());
            }
            let mut next = if wait { self.news.recv().ok() } else { self.news.try_recv().ok() };
            while let Some(news) = next {
                match news {
                    News::Granted(bytes) => {
                        self.unread -= bytes as i64;
                        self.read += bytes;
                    }
                    News::Stop => self.stopped = true,
                    News::Cancel => self.is_cancelled = true,
                    News::Peer(what) => self.from_peers.push_back(what),
                }
                next = self.news.try_recv().ok();
            }
            if self.is_cancelled { Err(cancelled()) } else { Ok(()) }
        }
    }

    impl Team for Threads {
        fn size(&self) -> usize {
            self.size
        }

        fn node(&self, worker: usize) -> u64 {
            self.nodes[worker]
        }

        fn start(&mut self, _: &mut Session, work: Vec<Vec<u8>>) -> SqlResult<()> {
            let mut news = Vec::new();
            for _ in &work {
                let (to, from) = channel();
                self.workers.push(to);
                news.push(from);
            }
            for ((number, work), news) in work.into_iter().enumerate().zip(news) {
                let (out, crew) = (self.arrivals.0.clone(), self.crew.clone());
                let peers = self.workers.clone();
                self.threads.push(std::thread::spawn(move || {
                    let mut kit = (crew.make)();
                    let end = out.clone();
                    let line = Line {
                        number,
                        out,
                        news,
                        peers,
                        from_peers: VecDeque::new(),
                        unread: 0,
                        read: 0,
                        stopped: false,
                        is_cancelled: false,
                        most: crew.most,
                    };
                    let line = Rc::new(RefCell::new(line));
                    if run_fragment(&mut kit.session, &work, line.clone()).is_err() {
                        crew.failed.fetch_add(1, Relaxed);
                        let line = line.borrow();
                        for peer in (0..line.peers.len()).filter(|peer| *peer != number) {
                            line.tell(peer, PeerArrival::Gone(number));
                        }
                    }
                    // Nobody listens any more when the statement failed.
                    let _ = end.send(Arrival::Gone(number));
                }));
            }
            Ok(())
        }

        fn receive(&mut self, _: &mut Session, wait: bool) -> SqlResult<Arrival> {
            if wait {
                return self.arrivals.1.recv().map_err(|_| cancelled());
            }
            Ok(self.arrivals.1.try_recv().unwrap_or(Arrival::Nothing))
        }

        fn grant(&mut self, _: &mut Session, worker: usize, bytes: u64) -> SqlResult<()> {
            // One that ended reads nothing.
            let _ = self.workers[worker].send(News::Granted(bytes));
            Ok(())
        }

        fn stop(&mut self, _: &mut Session) -> SqlResult<()> {
            self.workers.iter().for_each(|worker| {
                let _ = worker.send(News::Stop);
            });
            Ok(())
        }
    }

    impl Drop for Threads {
        fn drop(&mut self) {
            self.workers.iter().for_each(|worker| {
                let _ = worker.send(News::Cancel);
            });
            for thread in self.threads.drain(..) {
                thread.join().expect("a worker");
            }
        }
    }

    fn launch(s: &mut Session, wanted: &[Option<u64>]) -> SqlResult<Option<Box<dyn Team>>> {
        let crew = s.slot::<Hired>().0.clone().expect("a crew");
        crew.launches.fetch_add(1, Relaxed);
        crew.asked.lock().expect("the nodes").push(wanted.to_vec());
        let there = || wanted.iter().map(|node| node.unwrap_or(0)).collect();
        let nodes = crew.moved.clone().unwrap_or_else(there);
        let size = crew.free.min(wanted.len());
        let (arrivals, workers, threads) = (channel(), Vec::new(), Vec::new());
        Ok((size > 0)
            .then(|| Box::new(Threads { size, nodes, crew, arrivals, workers, threads }) as _))
    }

    impl Crew {
        /// Puts it to work for a session.
        pub fn hire(kit: &mut Kit, make: fn() -> Kit, free: usize) -> Crew {
            Crew::at(kit, make, free, None)
        }

        /// The same with workers that are in these nodes wherever they are wanted.
        pub fn at(kit: &mut Kit, make: fn() -> Kit, free: usize, moved: Option<Vec<u64>>) -> Crew {
            let (most, failed, launches, asked) = Default::default();
            let crew = Crew { make, free, most, failed, launches, asked, moved };
            kit.session.slot::<Hired>().0 = Some(crew.clone());
            *kit.session.slot::<Carrier>() = Carrier(Some(launch));
            crew
        }

        pub fn most(&self) -> i64 {
            self.most.load(Relaxed)
        }

        /// How many could not send their last frame: they were cancelled.
        pub fn failed(&self) -> usize {
            self.failed.load(Relaxed)
        }

        pub fn asked(&self) -> Vec<Vec<Option<u64>>> {
            self.asked.lock().expect("the nodes").clone()
        }

        pub fn launches(&self) -> usize {
            self.launches.load(Relaxed)
        }
    }
}
