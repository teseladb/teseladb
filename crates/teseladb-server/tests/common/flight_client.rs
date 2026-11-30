//! A client of gRPC over HTTP/2 by prior knowledge for the tests of the port of Flight SQL (025 FR-076): the node
//! has no blocking client of HTTP/2; only the tests do.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use teseladb_http::grpc;
use teseladb_http::hpack::{Decoder, Encoder, Field};
use teseladb_http::http2::PREFACE;
use teseladb_http::http2_frames::{flag, kind};
use teseladb_server::sql::flight::SERVICE;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    let len = u32::try_from(payload.len()).unwrap().to_be_bytes();
    out.extend_from_slice(&len[1..]);
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// What a call answered: its messages and its status.
#[derive(Debug)]
pub struct Answered {
    pub messages: Vec<Vec<u8>>,
    pub status: i32,
    pub message: String,
    /// The fields of its metadata, initial and trailing, without the pseudo-fields.
    pub headers: Vec<(String, String)>,
}

impl Answered {
    /// The value of metadata field `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// A client of gRPC over HTTP/2 by prior knowledge.
pub struct H2 {
    s: TcpStream,
    enc: Encoder,
    dec: Decoder,
    buf: Vec<u8>,
    next: u32,
}

impl H2 {
    pub fn connect(at: SocketAddr) -> H2 {
        let mut s = TcpStream::connect(at).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let mut hello = PREFACE.to_vec();
        hello.extend(frame(kind::SETTINGS, 0, 0, &[]));
        // A window large enough for every answer of the tests.
        hello.extend(frame(kind::WINDOW_UPDATE, 0, 0, &(1u32 << 30).to_be_bytes()));
        s.write_all(&hello).unwrap();
        H2 { s, enc: Encoder::new(), dec: Decoder::new(4096, 1 << 20), buf: Vec::new(), next: 1 }
    }

    /// The next frame: its kind, flags, stream and payload.
    fn frame(&mut self) -> Option<(u8, u8, u32, Vec<u8>)> {
        loop {
            if self.buf.len() >= 9 {
                let len = usize::from(self.buf[0]) << 16
                    | usize::from(self.buf[1]) << 8
                    | usize::from(self.buf[2]);
                if self.buf.len() >= 9 + len {
                    let (kind, flags) = (self.buf[3], self.buf[4]);
                    let stream =
                        u32::from_be_bytes(self.buf[5..9].try_into().unwrap()) & 0x7FFF_FFFF;
                    let payload = self.buf[9..9 + len].to_vec();
                    self.buf.drain(..9 + len);
                    return Some((kind, flags, stream, payload));
                }
            }
            let mut more = vec![0u8; 64 << 10];
            let n = self.s.read(&mut more).ok()?;
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&more[..n]);
        }
    }

    /// Calls `method` with `messages`; `metadata` goes with the call's fields.
    pub fn call(
        &mut self,
        method: &str,
        messages: &[Vec<u8>],
        metadata: &[(&str, &str)],
    ) -> Answered {
        let stream = self.send(method, messages, metadata);
        self.answers(&[stream]).remove(0)
    }

    /// Starts a call of `method` with `messages` without waiting for its answer: its stream, for [`H2::answers`].
    pub fn send(&mut self, method: &str, messages: &[Vec<u8>], metadata: &[(&str, &str)]) -> u32 {
        let stream = self.next;
        self.next += 2;
        let path = format!("/{SERVICE}/{method}");
        let mut fields = vec![
            Field::new(":method", "POST"),
            Field::new(":scheme", "http"),
            Field::new(":path", path.as_str()),
            Field::new(":authority", "localhost"),
            Field::new("content-type", "application/grpc"),
            Field::new("te", "trailers"),
        ];
        fields.extend(metadata.iter().map(|(k, v)| Field::new(*k, *v)));
        let block = self.enc.encode(&fields);
        let mut body = Vec::new();
        for m in messages {
            grpc::write_message(m, &mut body);
        }
        let mut out = frame(kind::HEADERS, flag::END_HEADERS, stream, &block);
        out.extend(frame(kind::DATA, flag::END_STREAM, stream, &body));
        self.s.write_all(&out).unwrap();
        stream
    }

    /// The answers of the calls of `streams`, in their order, once each has its status (or the connection ended).
    /// The data of a stream is taken as it comes and its window given back, so a long stream does not stall.
    pub fn answers(&mut self, streams: &[u32]) -> Vec<Answered> {
        let mut data: Vec<Vec<u8>> = vec![Vec::new(); streams.len()];
        let mut status: Vec<Option<i32>> = vec![None; streams.len()];
        let mut message: Vec<String> = vec![String::new(); streams.len()];
        let mut headers: Vec<Vec<(String, String)>> = vec![Vec::new(); streams.len()];
        while status.iter().any(Option::is_none) {
            let Some((k, flags, id, payload)) = self.frame() else { break };
            let at = streams.iter().position(|s| *s == id);
            match k {
                kind::SETTINGS if flags & flag::ACK == 0 => {
                    self.s.write_all(&frame(kind::SETTINGS, flag::ACK, 0, &[])).unwrap();
                }
                kind::HEADERS => {
                    let fields = self.dec.decode(&payload).unwrap();
                    let Some(at) = at else { continue };
                    for f in fields {
                        let (name, value) = (
                            String::from_utf8(f.name).unwrap(),
                            String::from_utf8(f.value).unwrap(),
                        );
                        if !name.starts_with(':') {
                            headers[at].push((name.clone(), value.clone()));
                        }
                        match name.as_str() {
                            "grpc-status" => status[at] = value.parse().ok(),
                            "grpc-message" => message[at] = value,
                            ":status" => assert_eq!(value, "200"),
                            _ => {}
                        }
                    }
                }
                kind::DATA => {
                    if !payload.is_empty() {
                        let took = u32::try_from(payload.len()).unwrap().to_be_bytes();
                        self.s.write_all(&frame(kind::WINDOW_UPDATE, 0, id, &took)).unwrap();
                    }
                    if let Some(at) = at {
                        data[at].extend_from_slice(&payload);
                    }
                }
                _ => {}
            }
        }
        data.iter()
            .zip(status)
            .zip(message)
            .zip(headers)
            .map(|(((data, status), message), headers)| Answered {
                messages: grpc::read_messages(data, usize::MAX).unwrap_or_default(),
                status: status.unwrap_or(-1),
                message,
                headers,
            })
            .collect()
    }
}
