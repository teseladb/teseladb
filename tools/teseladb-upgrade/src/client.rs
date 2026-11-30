//! A client of the wire protocol for the checks: one `OP_MSG` with its body section out, one back.
//! The nodes run with `--insecure`, so no authentication; the messages are written here, not with
//! `teseladb-wire`, so that the tool speaks to 0.2.2 and to this binary exactly as a driver does.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use teseladb_bson::{Document, RawDoc, Value};

/// Longest a request waits for its answer: a `setFeatureCompatibilityVersion` that waits for the
/// compactions answers within its `maxTimeMS`, below this.
const TIMEOUT: Duration = Duration::from_secs(120);
/// The operation code of `OP_MSG`.
const OP_MSG: i32 = 2013;
/// Bytes of a message's header.
const HEADER: usize = 16;
/// The largest reply the tool takes.
const MAX_REPLY: usize = 48 << 20;

/// One connection to a node's clients' port.
pub struct Client {
    stream: TcpStream,
    next_id: i32,
}

/// What a command answered: its body, or why it did not answer.
#[derive(Debug)]
pub enum Reply {
    /// The node answered `ok: 1`.
    Ok(Document),
    /// The node answered an error: its code (0 without one) and message.
    Failed(i32, String),
}

impl Client {
    /// Connects to `addr` within `wait`.
    pub fn connect(addr: SocketAddr, wait: Duration) -> Result<Client, String> {
        let stream = TcpStream::connect_timeout(&addr, wait).map_err(|e| format!("{addr}: {e}"))?;
        stream.set_nodelay(true).map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
        Ok(Client { stream, next_id: 0 })
    }

    /// Runs `command` on database `db`.
    pub fn run(&mut self, db: &str, mut command: Document) -> Result<Reply, String> {
        command.insert("$db", db);
        let body = command.to_bytes().map_err(|e| format!("{e:?}"))?;
        self.next_id = self.next_id.wrapping_add(1);
        self.stream.write_all(&encode(self.next_id, &body)?).map_err(|e| e.to_string())?;
        let mut header = [0u8; HEADER];
        self.stream.read_exact(&mut header).map_err(|e| e.to_string())?;
        let length = usize::try_from(word(&header, 0)).map_err(|_| "a negative length")?;
        if !(HEADER..=MAX_REPLY).contains(&length) {
            return Err(format!("a reply of {length} bytes"));
        }
        let mut rest = vec![0u8; length - HEADER];
        self.stream.read_exact(&mut rest).map_err(|e| e.to_string())?;
        if word(&header, 12) != OP_MSG {
            return Err(format!("a reply with operation code {}", word(&header, 12)));
        }
        reply_of(&rest)
    }

    /// [`Client::run`], an error unless the node answered `ok: 1`.
    pub fn ok(&mut self, db: &str, command: Document) -> Result<Document, String> {
        match self.run(db, command)? {
            Reply::Ok(d) => Ok(d),
            Reply::Failed(code, msg) => Err(format!("error {code}: {msg}")),
        }
    }
}

/// The little-endian `i32` of `b` at `at`.
fn word(b: &[u8], at: usize) -> i32 {
    let mut w = [0u8; 4];
    w.copy_from_slice(&b[at..at + 4]);
    i32::from_le_bytes(w)
}

/// An `OP_MSG` of request `id` with `body` as its only section.
pub fn encode(id: i32, body: &[u8]) -> Result<Vec<u8>, String> {
    let length = i32::try_from(HEADER + 4 + 1 + body.len()).map_err(|_| "a command too large")?;
    let mut out = Vec::with_capacity(HEADER + 5 + body.len());
    for w in [length, id, 0, OP_MSG] {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(0);
    out.extend_from_slice(body);
    Ok(out)
}

/// The reply in `rest`, the message after its header: flags, then a body section.
pub fn reply_of(rest: &[u8]) -> Result<Reply, String> {
    if rest.len() < 5 || rest[4] != 0 {
        return Err("a reply without a body section first".to_owned());
    }
    let raw = RawDoc::from_bytes(&rest[5..]).map_err(|e| format!("{e:?}"))?;
    let body = Document::from(raw);
    let ok = match body.get("ok") {
        Some(Value::Double(v)) => *v == 1.0,
        Some(Value::Int32(v)) => *v == 1,
        Some(Value::Int64(v)) => *v == 1,
        _ => false,
    };
    let code = |d: &Document| match d.get("code") {
        Some(Value::Int32(c)) => *c,
        Some(Value::Int64(c)) => i32::try_from(*c).unwrap_or(0),
        _ => 0,
    };
    let msg = |d: &Document| match d.get("errmsg") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    if !ok {
        return Ok(Reply::Failed(code(&body), msg(&body)));
    }
    // A write that reached the node and failed in it is a failure of the check as well.
    if let Some(Value::Array(errors)) = body.get("writeErrors")
        && let Some(Value::Document(first)) = errors.first()
    {
        return Ok(Reply::Failed(code(first), msg(first)));
    }
    Ok(Reply::Ok(body))
}

/// The number in `field` of `d`.
pub fn number(d: &Document, field: &str) -> Option<i64> {
    match d.get(field)? {
        Value::Int32(v) => Some(i64::from(*v)),
        Value::Int64(v) => Some(*v),
        // A count, whole.
        Value::Double(v) => Some(*v as i64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rest_of(body: &Document) -> Vec<u8> {
        let mut rest = vec![0, 0, 0, 0, 0];
        rest.extend_from_slice(&body.to_bytes().unwrap());
        rest
    }

    #[test]
    fn a_message_carries_its_length_its_id_and_one_body_section() {
        let body = Document::new().with("ping", 1).to_bytes().unwrap();
        let msg = encode(7, &body).unwrap();
        assert_eq!(usize::try_from(word(&msg, 0)).unwrap(), msg.len());
        assert_eq!((word(&msg, 4), word(&msg, 8), word(&msg, 12)), (7, 0, OP_MSG));
        assert_eq!(msg[HEADER + 4], 0);
        assert_eq!(&msg[HEADER + 5..], &body[..]);
    }

    #[test]
    fn replies_are_successes_failures_or_failed_writes() {
        let ok = Document::new().with("n", 3).with("ok", 1.0);
        assert!(matches!(reply_of(&rest_of(&ok)), Ok(Reply::Ok(_))));
        let failed = Document::new().with("ok", 0.0).with("code", 115).with("errmsg", "no");
        let Ok(Reply::Failed(115, m)) = reply_of(&rest_of(&failed)) else { panic!() };
        assert_eq!(m, "no");
        let error = Document::new().with("code", 11000).with("errmsg", "dup");
        let write = Document::new().with("ok", 1.0).with("writeErrors", vec![Value::from(error)]);
        assert!(matches!(reply_of(&rest_of(&write)), Ok(Reply::Failed(11000, _))));
        assert!(reply_of(&[0, 0, 0, 0, 1]).is_err(), "a sequence section first");
        assert_eq!(number(&ok, "n"), Some(3));
    }
}
