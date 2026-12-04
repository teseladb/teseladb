//! The joining side of the inter-node protocol: a node without an id sends `Hello` with
//! `node_id = 0` and a `JoinRequest`, and waits for the cluster's decision on the same connection.
//! The acceptor's side runs on the engine (`engine_peers`).
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use teseladb_io::handshake::{HandshakeError, JoinRequest, request_join};
use teseladb_io::peer::{
    Hello, JOIN_INFERENCE_VERSION, PeerMsg, Versions, decode_frame, encode_frame,
};
use teseladb_types::NodeId;

const CLUSTER: [u8; 16] = [7; 16];

fn hello(node: u64, addr: &str) -> Hello {
    Hello {
        cluster_id: CLUSTER,
        node_id: NodeId(node),
        core: 0,
        cores: 1,
        peer_addr: addr.into(),
        http_addr: String::new(),
        native_addr: String::new(),
        versions: Versions::OWN,
    }
}

fn request() -> JoinRequest {
    JoinRequest {
        name: "n4".into(),
        peer_addr: "127.0.0.1:1".into(),
        http_addr: "127.0.0.1:2".into(),
        native_addr: "127.0.0.1:3".into(),
        cores: 0,
        inference: vec![1, 2, 3],
    }
}

/// An acceptor that speaks `versions`: it answers the joiner's `Hello`, refuses its join and gives back the
/// `JoinRequest` it read.
fn refusing_acceptor(versions: Versions) -> (String, thread::JoinHandle<PeerMsg>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let local = Hello { versions, ..hello(1, &addr) };
    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut frames = Vec::new();
        while frames.len() < 2 {
            let n = s.read(&mut chunk).unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&chunk[..n]);
            let mut at = 0;
            frames.clear();
            while let Ok(Some((msg, used))) = decode_frame(&buf[at..]) {
                frames.push(msg);
                at += used;
            }
            if frames.len() == 1 {
                s.write_all(&frame(&PeerMsg::Hello(local.clone()))).unwrap();
            }
        }
        s.write_all(&frame(&PeerMsg::JoinResponse(Err("refused".into())))).unwrap();
        frames.pop().unwrap()
    });
    (addr, server)
}

/// 026 T082 (FR-017): a joining node sends what it announces of its inference to a leader that reads it (protocol
/// [`JOIN_INFERENCE_VERSION`]), and the request of before to a leader of an earlier protocol, which would refuse the
/// bytes it does not know.
#[test]
fn a_join_carries_the_inference_only_to_a_leader_that_reads_it() {
    assert_eq!(JOIN_INFERENCE_VERSION, 10);
    let inference = |m: &PeerMsg| match m {
        PeerMsg::JoinRequest(r) => r.inference.clone(),
        other => panic!("{other:?}"),
    };
    let (addr, server) = refusing_acceptor(Versions::OWN);
    assert_eq!(request_join(&addr, &request()).unwrap(), Err("refused".to_owned()));
    assert_eq!(inference(&server.join().unwrap()), vec![1, 2, 3]);
    let older = Versions { max: JOIN_INFERENCE_VERSION - 1, ..Versions::OWN };
    let (addr, server) = refusing_acceptor(older);
    assert_eq!(request_join(&addr, &request()).unwrap(), Err("refused".to_owned()));
    assert!(inference(&server.join().unwrap()).is_empty());
}

fn frame(msg: &PeerMsg) -> Vec<u8> {
    let mut out = Vec::new();
    encode_frame(msg, false, &mut out).unwrap();
    out
}

#[test]
fn a_join_answered_with_another_frame_is_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let local = hello(1, &addr);
    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        // The joiner's Hello and JoinRequest, then an answer that is not a JoinResponse.
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut seen = 0;
        while seen < 2 {
            let n = s.read(&mut chunk).unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&chunk[..n]);
            seen = 0;
            let mut at = 0;
            while let Ok(Some((_, used))) = decode_frame(&buf[at..]) {
                seen += 1;
                at += used;
            }
            if seen == 1 {
                s.write_all(&frame(&PeerMsg::Hello(local.clone()))).unwrap();
            }
        }
        s.write_all(&frame(&PeerMsg::Goodbye { reason: "no".into() })).unwrap();
    });
    let r = request_join(&addr, &request());
    assert!(matches!(r, Err(HandshakeError::UnexpectedFrame)), "{r:?}");
    server.join().unwrap();
}

#[test]
fn an_address_that_does_not_resolve_is_an_error() {
    assert!(matches!(
        request_join("no-such-host.invalid:1", &request()),
        Err(HandshakeError::Io(_))
    ));
}
