//! 026 T319 (FR-083, 007 `peer-frames.md` 0x5F): the frames of embedding on another node and the leader's choices,
//! in this process. The leader puts in a request the texts that fit and whose vectors fit in the answer, embeds a text
//! that does not fit alone on its own threads, and turns to another node, or to its own threads, when a node refuses
//! or does not answer in its time. Whoever receives a frame over 4 MiB closes the connection.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use teseladb_embed::encoder::input::Role;
use teseladb_embed::encoder::job::{Embedding, TextOutput};
use teseladb_io::peer::{
    FrameError, INFER_FRAMES_VERSION, INFER_KIND, InferFrame, InferMode, InferRefusal, InferReply,
    InferRequest, InferResponse, InferText, MAX_INFER_FRAME_LEN, PeerMsg, carries, decode_frame,
    encode_frame, encode_frame_for, version_for,
};
use teseladb_server::embed_infer::{InferAsk, InferError};
use teseladb_server::embed_remote::{Calls, Link, Remote, embed_on, pack, serve_with};
use teseladb_server::inference_pool::QueueKind;
use teseladb_types::NodeId;

/// The model of the cases.
const MODEL: &str = "acme/graph";
/// The dimensions of its vectors: 4 KiB of float32 per text.
const DIMS: u32 = 1024;
/// How long the leader waits for one node in the cases of a slow node.
const PER_NODE: Duration = Duration::from_millis(300);

fn ask(deadline: Duration) -> InferAsk<'static> {
    InferAsk {
        queue: QueueKind::Indexing,
        tenant: 1,
        model: MODEL,
        sha256: [7; 32],
        role: Role::Document,
        dimensions: Some(DIMS),
        deadline: Instant::now() + deadline,
        watch: None,
    }
}

fn request(texts: Vec<String>) -> InferRequest {
    InferRequest {
        req: 1,
        model: MODEL.to_owned(),
        version: 1,
        sha256: [7; 32],
        mode: InferMode::Document,
        dimensions: DIMS,
        texts,
    }
}

/// The frame of `msg`, written for a node of the protocol of the inference frames.
fn frame_of(msg: &PeerMsg) -> Result<Vec<u8>, FrameError> {
    let mut out = Vec::new();
    encode_frame_for(msg, false, INFER_FRAMES_VERSION, &mut out).map(|()| out)
}

/// The answer to `texts` with every vector, the first value of each its text's position.
fn answer(req: u64, from: usize, count: usize) -> InferResponse {
    let texts = (0..count)
        .map(|i| {
            let mut v = vec![0.5f32; DIMS as usize];
            v[0] = (from + i) as f32;
            InferText { index: i as u32, tokens: 3, truncated: false, result: Ok(v) }
        })
        .collect();
    InferResponse { req, reply: InferReply::Texts(texts) }
}

/// A node that answers each request with its vectors from a thread of its own, a node that refuses it for lack of the
/// model, or a node that never answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Behaviour {
    Answers,
    LacksTheModel,
    Silent,
}

/// The links of the cases: what each node does, and what it was sent.
struct Nodes {
    calls: Arc<Calls>,
    behaviour: Vec<(NodeId, Behaviour)>,
    sent: Mutex<Vec<(NodeId, usize)>>,
    /// Where the next text of an answering node starts, so its answer says which texts it embedded.
    next: AtomicUsize,
}

impl Nodes {
    fn new(behaviour: &[(u64, Behaviour)]) -> Nodes {
        Nodes {
            calls: Arc::new(Calls::default()),
            behaviour: behaviour.iter().map(|(n, b)| (NodeId(*n), *b)).collect(),
            sent: Mutex::new(Vec::new()),
            next: AtomicUsize::new(0),
        }
    }

    fn sent(&self) -> Vec<(NodeId, usize)> {
        self.sent.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Link for Nodes {
    fn send(&self, to: NodeId, frame: InferFrame) -> bool {
        let InferFrame::Request(r) = frame else { return false };
        // Every request crosses as a frame of at most 4 MiB.
        let bytes = frame_of(&PeerMsg::Infer(InferFrame::Request(r.clone()))).expect("written");
        assert!(bytes.len() <= MAX_INFER_FRAME_LEN, "{} bytes", bytes.len());
        self.sent.lock().unwrap_or_else(PoisonError::into_inner).push((to, r.texts.len()));
        let behaviour = self.behaviour.iter().find(|(n, _)| *n == to).map(|(_, b)| *b);
        let calls = Arc::clone(&self.calls);
        match behaviour {
            Some(Behaviour::Answers) => {
                let from = self.next.fetch_add(r.texts.len(), Ordering::SeqCst);
                std::thread::spawn(move || calls.deliver(to, answer(r.req, from, r.texts.len())));
            }
            Some(Behaviour::LacksTheModel) => {
                let reply = InferReply::Refused(InferRefusal::NoModel);
                std::thread::spawn(move || calls.deliver(to, InferResponse { req: r.req, reply }));
            }
            Some(Behaviour::Silent) | None => {}
        }
        true
    }
}

/// The leader's own threads: a vector whose first value is minus the text's length.
fn own_threads(
    seen: &Mutex<Vec<String>>,
) -> impl Fn(Vec<String>) -> Result<Vec<TextOutput>, InferError> + '_ {
    move |texts| {
        let outputs = texts
            .iter()
            .map(|t| TextOutput {
                result: Ok(Embedding::Dense(vec![-(t.len() as f32); DIMS as usize])),
                tokens: 1,
                truncated: false,
            })
            .collect();
        seen.lock().unwrap_or_else(PoisonError::into_inner).extend(texts);
        Ok(outputs)
    }
}

/// A leader without threads of its own.
fn no_threads(_: Vec<String>) -> Result<Vec<TextOutput>, InferError> {
    Err(InferError::QueueFull)
}

fn first_values(outputs: &[TextOutput]) -> Vec<f32> {
    outputs
        .iter()
        .map(|o| match &o.result {
            Ok(Embedding::Dense(v)) => v[0],
            other => panic!("no vector: {other:?}"),
        })
        .collect()
}

pub fn no_infer_frame_passes_four_mib_with_its_header() {
    // Texts of 2 KiB and vectors of 4 KiB: each request and its fullest answer fit in 4 MiB with their header.
    let texts: Vec<String> = (0..3_000).map(|i| format!("{i:>2048}")).collect();
    let packing = pack(&texts, MODEL, DIMS);
    assert!(packing.alone.is_empty());
    for indexes in &packing.requests {
        let r = request(indexes.iter().map(|i| texts[*i].clone()).collect());
        let bytes = frame_of(&PeerMsg::Infer(InferFrame::Request(r))).expect("a request fits");
        assert!(bytes.len() <= MAX_INFER_FRAME_LEN, "a request of {} bytes", bytes.len());
        let full = answer(1, 0, indexes.len());
        let bytes = frame_of(&PeerMsg::Infer(InferFrame::Response(full))).expect("an answer fits");
        assert!(bytes.len() <= MAX_INFER_FRAME_LEN, "an answer of {} bytes", bytes.len());
        // The same answer with every text left without a vector, each with a long reason, fits too.
        let reasons = (0..indexes.len())
            .map(|i| InferText {
                index: i as u32,
                tokens: 0,
                truncated: false,
                result: Err("x".repeat(10_000)),
            })
            .collect();
        let refused = InferResponse { req: 1, reply: InferReply::Texts(reasons) };
        let bytes = frame_of(&PeerMsg::Infer(InferFrame::Response(refused))).expect("fits");
        assert!(bytes.len() <= MAX_INFER_FRAME_LEN, "an answer of {} bytes", bytes.len());
    }
    // A request over 4 MiB is not written.
    let over = request(vec!["x".repeat(MAX_INFER_FRAME_LEN)]);
    let written = frame_of(&PeerMsg::Infer(InferFrame::Request(over)));
    assert!(matches!(written, Err(FrameError::TooLarge { .. })), "{written:?}");
    let mut out = Vec::new();
    let over = request(vec!["x".repeat(MAX_INFER_FRAME_LEN)]);
    assert!(encode_frame(&PeerMsg::Infer(InferFrame::Request(over)), false, &mut out).is_err());
}

pub fn a_batch_whose_vectors_do_not_fit_one_answer_goes_in_several_requests() {
    // 2,000 short texts whose vectors take 8 MiB: two answers at least.
    let texts: Vec<String> = (0..2_000).map(|i| format!("texto {i}")).collect();
    let packing = pack(&texts, MODEL, DIMS);
    assert!(packing.requests.len() >= 2, "{} requests", packing.requests.len());
    let all: Vec<usize> = packing.requests.iter().flatten().copied().collect();
    assert_eq!(all, (0..texts.len()).collect::<Vec<_>>(), "each text once, in order");
    let nodes = Nodes::new(&[(2, Behaviour::Answers)]);
    let remote = Remote {
        calls: &nodes.calls,
        link: &nodes,
        nodes: &[NodeId(2)],
        version: 1,
        per_node: PER_NODE,
    };
    let seen = Mutex::new(Vec::new());
    let outputs =
        embed_on(&remote, &ask(Duration::from_secs(10)), texts.clone(), &own_threads(&seen))
            .expect("embedded");
    let sent = nodes.sent();
    assert_eq!(sent.len(), packing.requests.len(), "one request each: {sent:?}");
    assert!(seen.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
    let expected: Vec<f32> = (0..texts.len()).map(|i| i as f32).collect();
    assert_eq!(first_values(&outputs), expected);
}

pub fn a_text_that_does_not_fit_alone_is_embedded_on_the_leaders_threads() {
    let big = "y".repeat(5 << 20);
    let texts = vec![big.clone(), "gato".to_owned(), "perro".to_owned()];
    let packing = pack(&texts, MODEL, DIMS);
    assert_eq!(packing.alone, vec![0]);
    assert_eq!(packing.requests, vec![vec![1, 2]]);
    let nodes = Nodes::new(&[(2, Behaviour::Answers)]);
    let remote = Remote {
        calls: &nodes.calls,
        link: &nodes,
        nodes: &[NodeId(2)],
        version: 1,
        per_node: PER_NODE,
    };
    let seen = Mutex::new(Vec::new());
    let outputs = embed_on(&remote, &ask(Duration::from_secs(10)), texts, &own_threads(&seen))
        .expect("embedded");
    assert_eq!(*seen.lock().unwrap_or_else(PoisonError::into_inner), vec![big]);
    assert_eq!(nodes.sent(), vec![(NodeId(2), 2)]);
    assert_eq!(first_values(&outputs), vec![-((5 << 20) as f32), 0.0, 1.0]);
}

pub fn an_oversized_infer_frame_received_closes_the_connection() {
    // A header of 0x5F that declares more than 4 MiB is refused with its first five bytes, before the payload: the
    // reader of the connection stops there and closes it.
    let len = (MAX_INFER_FRAME_LEN - 4 + 1) as u32;
    let mut head = len.to_le_bytes().to_vec();
    head.extend_from_slice(&[INFER_KIND, 0, 0, 0]);
    assert!(matches!(decode_frame(&head[..5]), Err(FrameError::TooLarge { .. })));
    // One of exactly 4 MiB is read.
    let r = request(vec!["z".repeat(MAX_INFER_FRAME_LEN - 200)]);
    let bytes = frame_of(&PeerMsg::Infer(InferFrame::Request(r.clone()))).expect("fits");
    assert!(bytes.len() <= MAX_INFER_FRAME_LEN);
    let (read, used) = decode_frame(&bytes).expect("valid").expect("whole");
    assert_eq!((read, used), (PeerMsg::Infer(InferFrame::Request(r)), bytes.len()));
    // Nor is the frame sent to a node of protocol 10, whose connection does not carry it.
    let msg = PeerMsg::Infer(InferFrame::Response(answer(1, 0, 1)));
    assert!(!carries(INFER_FRAMES_VERSION - 1, &msg));
    assert!(carries(INFER_FRAMES_VERSION, &msg));
    assert!(matches!(
        encode_frame_for(&msg, false, INFER_FRAMES_VERSION - 1, &mut Vec::new()),
        Err(FrameError::NeedsVersion { .. })
    ));
    assert_eq!(version_for(0, &msg), INFER_FRAMES_VERSION);
}

pub fn a_node_without_the_model_refuses_the_request() {
    // This process holds no prepared model and runs no inference threads.
    let got = Arc::new(Mutex::new(None));
    let into = Arc::clone(&got);
    serve_with(
        request(vec!["gato".to_owned()]),
        Arc::new(move |r| {
            *into.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        }),
    );
    let reply =
        got.lock().unwrap_or_else(PoisonError::into_inner).take().expect("answered at once");
    assert_eq!(reply, InferResponse { req: 1, reply: InferReply::Refused(InferRefusal::NoModel) });
    // The leader turns to the next node without waiting for its time.
    let nodes = Nodes::new(&[(2, Behaviour::LacksTheModel), (3, Behaviour::Answers)]);
    let order = [NodeId(2), NodeId(3)];
    let remote = Remote {
        calls: &nodes.calls,
        link: &nodes,
        nodes: &order,
        version: 1,
        per_node: Duration::from_secs(5),
    };
    let started = Instant::now();
    let outputs =
        embed_on(&remote, &ask(Duration::from_secs(10)), vec!["gato".to_owned()], &no_threads)
            .expect("embedded on the other node");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(nodes.sent(), vec![(NodeId(2), 1), (NodeId(3), 1)]);
    assert_eq!(first_values(&outputs), vec![0.0]);
}

pub fn a_slow_node_gives_way_to_another_node_or_to_the_leaders_threads() {
    // To another node, once the slow one's time passed.
    let nodes = Nodes::new(&[(2, Behaviour::Silent), (3, Behaviour::Answers)]);
    let order = [NodeId(2), NodeId(3)];
    let remote =
        Remote { calls: &nodes.calls, link: &nodes, nodes: &order, version: 1, per_node: PER_NODE };
    let started = Instant::now();
    let outputs =
        embed_on(&remote, &ask(Duration::from_secs(10)), vec!["gato".to_owned()], &no_threads)
            .expect("embedded on the other node");
    assert!(started.elapsed() >= PER_NODE, "{:?}", started.elapsed());
    assert_eq!(first_values(&outputs), vec![0.0]);
    // A late answer of the slow node changes nothing.
    nodes.calls.deliver(NodeId(2), answer(1, 100, 1));
    // To the leader's own threads when no other node answers.
    let nodes = Nodes::new(&[(2, Behaviour::Silent)]);
    let remote = Remote {
        calls: &nodes.calls,
        link: &nodes,
        nodes: &[NodeId(2)],
        version: 1,
        per_node: PER_NODE,
    };
    let seen = Mutex::new(Vec::new());
    let outputs = embed_on(
        &remote,
        &ask(Duration::from_secs(10)),
        vec!["perro".to_owned()],
        &own_threads(&seen),
    )
    .expect("embedded on the leader");
    assert_eq!(first_values(&outputs), vec![-5.0]);
    // Without threads of its own the texts stay pending: the error is that of its threads.
    let nodes = Nodes::new(&[(2, Behaviour::Silent)]);
    let remote = Remote {
        calls: &nodes.calls,
        link: &nodes,
        nodes: &[NodeId(2)],
        version: 1,
        per_node: PER_NODE,
    };
    let r = embed_on(&remote, &ask(Duration::from_secs(10)), vec!["perro".to_owned()], &no_threads);
    assert_eq!(r, Err(InferError::QueueFull));
}
