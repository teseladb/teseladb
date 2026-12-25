use teseladb_rel_core::states;

use super::*;
use crate::statement_watch::tests::counting;
use crate::statement_watch::{STRETCH, Watch};

/// The model of the cases, which the view does not have.
const SHA256: [u8; 32] = [77; 32];
/// Two nodes, in the order they are asked when nothing tells them apart.
const NODES: [NodeId; 2] = [NodeId(2), NodeId(3)];

#[test]
fn the_least_loaded_node_is_asked_first() {
    let calls = Calls::default();
    let (busy, _call) = calls.open(NodeId(2));
    assert_eq!((calls.in_flight(NodeId(2)), calls.in_flight(NodeId(3))), (1, 0));
    assert_eq!(order(&calls), [NodeId(3), NodeId(2)]);
    calls.close(busy);
    assert_eq!(calls.in_flight(NodeId(2)), 0);
    assert_eq!(order(&calls), NODES);
}

#[test]
fn an_answer_that_does_not_say_each_text_is_no_answer() {
    let text = |index| InferText { index, tokens: 1, truncated: false, result: Ok(vec![1.0]) };
    assert!(outputs(vec![text(0), text(1)], 2).is_some());
    assert!(outputs(vec![text(0)], 2).is_none(), "a text missing");
    assert!(outputs(vec![text(0), text(0)], 1).is_none(), "a text twice");
    assert!(outputs(vec![text(5)], 1).is_none(), "an index past the request");
}

#[test]
fn a_job_that_failed_whole_is_refused_and_a_sparse_text_has_no_dense_vector() {
    assert_eq!(response(4, Err("budget".to_owned())), refused(4, InferRefusal::Busy));
    let sparse =
        TextOutput { result: Ok(Embedding::Sparse(vec![(1, 0.5)])), tokens: 2, truncated: true };
    let r = response(4, Ok(vec![sparse]));
    let InferReply::Texts(texts) = r.reply else { panic!("{r:?}") };
    assert_eq!(texts[0].result, Err(SPARSE.to_owned()));
    assert!(texts[0].truncated);
}

#[test]
fn a_view_is_kept_until_it_changes() {
    let v = InferenceView {
        nodes: vec![(NodeId(4), BTreeSet::from([[1; 32]]))],
        models: BTreeMap::from([([1; 32], (2, 384))]),
    };
    publish(v.clone());
    assert_eq!(*view(), v);
    assert_eq!(model_of(&[1; 32]), Some((2, 384)));
    assert_eq!(model_of(&[2; 32]), None);
}

/// The nodes in the order they would be asked.
fn order(calls: &Calls) -> [NodeId; 2] {
    let mut nodes = NODES;
    calls.arrange(&mut nodes);
    nodes
}

/// A link to nodes of which only `answers` answers and that of `drops` drops, and what was sent by it.
struct Nodes {
    calls: Arc<Calls>,
    answers: Option<NodeId>,
    drops: Option<NodeId>,
    sent: Mutex<Vec<NodeId>>,
}

impl Nodes {
    fn new(answers: Option<NodeId>) -> Nodes {
        Nodes { calls: Arc::default(), answers, drops: None, sent: Mutex::default() }
    }

    /// The nodes asked since the last time.
    fn asked(&self) -> Vec<NodeId> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    /// Embeds a text, waiting `per_node` for each node; no thread of this node embeds it.
    fn embed(
        &self,
        per_node: Duration,
        watch: Option<&Watch>,
    ) -> Result<Vec<TextOutput>, InferError> {
        let ask = InferAsk {
            queue: QueueKind::Query,
            tenant: 1,
            model: "acme/graph",
            sha256: SHA256,
            role: Role::Query,
            dimensions: Some(1),
            deadline: Instant::now() + Duration::from_secs(60),
            watch,
        };
        let remote = Remote { calls: &self.calls, link: self, nodes: &NODES, version: 1, per_node };
        embed_on(&remote, &ask, vec!["gato".to_owned()], &|_| Err(InferError::QueueFull))
    }
}

impl Link for Nodes {
    fn send(&self, to: NodeId, frame: InferFrame) -> bool {
        let InferFrame::Request(request) = frame else { return false };
        self.sent.lock().unwrap().push(to);
        if self.answers == Some(to) {
            self.calls.deliver(to, vector(request.req));
        }
        if self.drops == Some(to) {
            self.calls.lost(to, sending_core());
        }
        true
    }
}

fn vector(req: u64) -> InferResponse {
    let text = InferText { index: 0, tokens: 1, truncated: false, result: Ok(vec![1.0]) };
    InferResponse { req, reply: InferReply::Texts(vec![text]) }
}

#[test]
fn a_node_that_did_not_answer_is_asked_after_the_others_until_it_does() {
    let nodes = Nodes::new(Some(NodeId(3)));
    nodes.embed(Duration::from_millis(50), None).expect("the second node embeds");
    assert_eq!(nodes.asked(), [NodeId(2), NodeId(3)]);
    nodes.embed(REMOTE_WAIT, None).expect("the second node embeds");
    assert_eq!(nodes.asked(), [NodeId(3)], "the silent one is not waited for again");
    // Its answer, late as it is, puts it back in its place.
    nodes.calls.deliver(NodeId(2), vector(1));
    assert_eq!(order(&nodes.calls), NODES);
}

#[test]
fn a_node_set_aside_goes_back_to_its_place_after_a_while() {
    let calls = Calls::default();
    calls.silent(NodeId(2));
    assert_eq!(order(&calls), [NodeId(3), NodeId(2)]);
    calls.set_aside().insert(NodeId(2), Instant::now());
    assert_eq!(order(&calls), NODES);
}

#[test]
fn a_request_whose_link_drops_turns_to_another_node_at_once() {
    let nodes = Nodes { drops: Some(NodeId(2)), ..Nodes::new(Some(NodeId(3))) };
    let began = Instant::now();
    nodes.embed(REMOTE_WAIT, None).expect("the second node embeds");
    assert!(began.elapsed() < REMOTE_WAIT / 2, "{:?}", began.elapsed());
    assert_eq!(nodes.asked(), [NodeId(2), NodeId(3)]);
    assert_eq!(order(&nodes.calls), [NodeId(3), NodeId(2)]);
}

#[test]
fn the_link_of_another_core_wakes_nobody() {
    let calls = Calls::default();
    let (_, call) = calls.open(NodeId(2));
    calls.lost(NodeId(2), sending_core() + 1);
    assert!(!call.waiter.wait(Some(Instant::now())));
    calls.lost(NodeId(3), sending_core());
    assert!(!call.waiter.wait(Some(Instant::now())));
    calls.lost(NodeId(2), sending_core());
    assert!(call.waiter.wait(Some(Instant::now())));
}

#[test]
fn a_statement_looks_at_its_session_while_it_waits_for_a_node() {
    let nodes = Nodes::new(Some(NodeId(3)));
    let (watch, looks) = counting(usize::MAX);
    nodes.embed(STRETCH * 9 / 2, Some(&watch)).expect("the second node embeds");
    // Five for the silent node and one for the other.
    assert_eq!(looks.get(), 6);
}

#[test]
fn a_statement_that_is_cancelled_stops_waiting_for_the_nodes() {
    let nodes = Nodes::new(None);
    let (watch, _) = counting(2);
    let began = Instant::now();
    assert_eq!(nodes.embed(REMOTE_WAIT, Some(&watch)), Err(InferError::Ended));
    assert!(began.elapsed() < REMOTE_WAIT / 2, "{:?}", began.elapsed());
    assert_eq!(watch.take_error().map(|e| e.code), Some(states::QUERY_CANCELED));
    assert_eq!(nodes.asked(), [NodeId(2)], "no other node is asked");
    assert_eq!(nodes.calls.in_flight(NodeId(2)), 0);
    // The node may well have answered in its time.
    assert_eq!(order(&nodes.calls), NODES);
}
