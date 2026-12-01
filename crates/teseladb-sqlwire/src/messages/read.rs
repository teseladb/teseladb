//! The messages of the BI protocol read from the bytes received so far: the frame and its limit, the body field by
//! field, the untagged first message and each side's tagged ones.

use super::*;

/// A reader over the body of one message.
struct Body<'a> {
    bytes: &'a [u8],
}

impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if self.bytes.len() < n {
            return Err(WireError::Malformed("the message ends early"));
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    fn i16(&mut self) -> Result<i16, WireError> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32, WireError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn count(&mut self) -> Result<usize, WireError> {
        usize::try_from(self.i16()?).map_err(|_| WireError::Malformed("negative count"))
    }

    fn str(&mut self) -> Result<String, WireError> {
        let nul = self
            .bytes
            .iter()
            .position(|&b| b == 0)
            .ok_or(WireError::Malformed("text without its end"))?;
        let text = self.take(nul)?;
        self.take(1)?;
        std::str::from_utf8(text)
            .map(str::to_owned)
            .map_err(|_| WireError::Malformed("text is not UTF-8"))
    }

    fn value(&mut self) -> Result<Option<Vec<u8>>, WireError> {
        match self.i32()? {
            -1 => Ok(None),
            n => {
                let n = usize::try_from(n)
                    .map_err(|_| WireError::Malformed("negative length of a value"))?;
                Ok(Some(self.take(n)?.to_vec()))
            }
        }
    }

    fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes).to_vec()
    }

    fn done(&self) -> Result<(), WireError> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(WireError::Malformed("bytes after the message"))
        }
    }

    fn fields(&mut self) -> Result<Vec<(u8, String)>, WireError> {
        let mut out = Vec::new();
        loop {
            match self.u8()? {
                0 => return Ok(out),
                code => out.push((code, self.str()?)),
            }
        }
    }

    /// `count` items, refusing a count the bytes left cannot hold at `min` bytes each before allocating for it.
    fn items<T>(
        &mut self,
        min: usize,
        mut item: impl FnMut(&mut Self) -> Result<T, WireError>,
    ) -> Result<Vec<T>, WireError> {
        let n = self.count()?;
        if n.saturating_mul(min) > self.bytes.len() {
            return Err(WireError::Malformed("more items than bytes"));
        }
        (0..n).map(|_| item(self)).collect()
    }
}

/// The type, the body and the length of the tagged message at the start of `bytes`, if it has arrived whole.
fn frame(bytes: &[u8], limit: usize) -> Result<Option<(u8, &[u8], usize)>, WireError> {
    if bytes.len() < HEADER {
        return Ok(None);
    }
    let declared = i32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let len =
        usize::try_from(declared).ok().filter(|&n| n >= 4).ok_or(WireError::Malformed("length"))?;
    if len + 1 > limit {
        return Err(WireError::TooLarge { len: len + 1, limit });
    }
    if bytes.len() < len + 1 {
        return Ok(None);
    }
    Ok(Some((bytes[0], &bytes[HEADER..len + 1], len + 1)))
}

/// The first message of a connection, if it has arrived whole: [`UNAUTHENTICATED_MAX_MESSAGE`] bytes at most.
pub fn read_initial(bytes: &[u8]) -> Result<Option<(Initial, usize)>, WireError> {
    if bytes.len() < 4 {
        return Ok(None);
    }
    let declared = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let len =
        usize::try_from(declared).ok().filter(|&n| n >= 8).ok_or(WireError::Malformed("length"))?;
    if len > UNAUTHENTICATED_MAX_MESSAGE {
        return Err(WireError::TooLarge { len, limit: UNAUTHENTICATED_MAX_MESSAGE });
    }
    if bytes.len() < len {
        return Ok(None);
    }
    let mut body = Body { bytes: &bytes[4..len] };
    let message = match body.i32()? {
        SSL_REQUEST => Initial::SslRequest,
        GSSENC_REQUEST => Initial::GssEncRequest,
        CANCEL_REQUEST => Initial::Cancel { process_id: body.i32()?, secret_key: body.i32()? },
        // A later minor version of 3 (3.2, which the clients of the protocol's version 18 may ask for): the node
        // answers it with the newest it speaks, 3.0, and goes on.
        version if version >> 16 == 3 => {
            let mut params = Vec::new();
            loop {
                if body.bytes.first() == Some(&0) {
                    body.take(1)?;
                    break;
                }
                let name = body.str()?;
                let value = body.str()?;
                if name == "client_encoding" && !is_utf8_name(&value) {
                    return Err(WireError::Unsupported("client_encoding"));
                }
                params.push((name, value));
            }
            match u16::try_from(version & 0xFFFF).unwrap_or(u16::MAX) {
                0 => Initial::Startup { params },
                minor => Initial::StartupNewer { minor, params },
            }
        }
        _ => return Err(WireError::Unsupported("protocol version")),
    };
    body.done()?;
    Ok(Some((message, len)))
}

/// Whether an encoding's name is UTF-8 by any of the spellings clients send.
fn is_utf8_name(name: &str) -> bool {
    let plain: String = name.chars().filter(|c| *c != '-' && *c != '_').collect();
    plain.eq_ignore_ascii_case("utf8") || plain.eq_ignore_ascii_case("unicode")
}

/// A message of the client, if it has arrived whole, of `limit` bytes at most.
pub fn read_frontend(bytes: &[u8], limit: usize) -> Result<Option<(Frontend, usize)>, WireError> {
    let Some((tag, body, used)) = frame(bytes, limit)? else {
        return Ok(None);
    };
    let mut b = Body { bytes: body };
    let message = match tag {
        b'Q' => Frontend::Query(b.str()?),
        b'P' => {
            Frontend::Parse { name: b.str()?, query: b.str()?, param_types: b.items(4, Body::u32)? }
        }
        b'B' => Frontend::Bind {
            portal: b.str()?,
            statement: b.str()?,
            param_formats: b.items(2, Body::i16)?,
            params: b.items(4, Body::value)?,
            result_formats: b.items(2, Body::i16)?,
        },
        b'D' => Frontend::Describe { target: Target::from_byte(b.u8()?)?, name: b.str()? },
        b'C' => Frontend::Close { target: Target::from_byte(b.u8()?)?, name: b.str()? },
        b'E' => Frontend::Execute { portal: b.str()?, max_rows: b.i32()? },
        b'S' => Frontend::Sync,
        b'H' => Frontend::Flush,
        b'X' => Frontend::Terminate,
        b'c' => Frontend::CopyDone,
        b'p' => Frontend::Password(b.rest()),
        b'd' => Frontend::CopyData(b.rest()),
        b'F' => Frontend::FunctionCall(b.rest()),
        b'f' => Frontend::CopyFail(b.str()?),
        _ => return Err(WireError::Malformed("message type")),
    };
    b.done()?;
    Ok(Some((message, used)))
}

/// A message of the node, if it has arrived whole: what a client and the tests read.
pub fn read_backend(bytes: &[u8]) -> Result<Option<(Backend, usize)>, WireError> {
    let Some((tag, body, used)) = frame(bytes, MAX_MESSAGE)? else {
        return Ok(None);
    };
    let mut b = Body { bytes: body };
    let message = match tag {
        b'R' => match b.i32()? {
            0 => Backend::AuthenticationOk,
            10 => {
                let mut mechanisms = Vec::new();
                while b.bytes.first().is_some_and(|&c| c != 0) {
                    mechanisms.push(b.str()?);
                }
                b.take(1)?;
                Backend::AuthenticationSasl(mechanisms)
            }
            11 => Backend::AuthenticationSaslContinue(b.rest()),
            12 => Backend::AuthenticationSaslFinal(b.rest()),
            _ => return Err(WireError::Unsupported("authentication request")),
        },
        b'K' => Backend::BackendKeyData { process_id: b.i32()?, secret_key: b.i32()? },
        b'2' => Backend::BindComplete,
        b'3' => Backend::CloseComplete,
        b'C' => Backend::CommandComplete(b.str()?),
        b'D' => Backend::DataRow(b.items(4, Body::value)?),
        b'I' => Backend::EmptyQueryResponse,
        b'E' => Backend::ErrorResponse(b.fields()?),
        b'N' => Backend::NoticeResponse(b.fields()?),
        b'n' => Backend::NoData,
        b'v' => {
            let newest_minor = b.i32()?;
            let count =
                usize::try_from(b.i32()?).map_err(|_| WireError::Malformed("negative count"))?;
            if count > b.bytes.len() {
                return Err(WireError::Malformed("more items than bytes"));
            }
            let unrecognized = (0..count).map(|_| b.str()).collect::<Result<_, _>>()?;
            Backend::NegotiateProtocolVersion { newest_minor, unrecognized }
        }
        b't' => Backend::ParameterDescription(b.items(4, Body::u32)?),
        b'S' => Backend::ParameterStatus { name: b.str()?, value: b.str()? },
        b'1' => Backend::ParseComplete,
        b's' => Backend::PortalSuspended,
        b'Z' => Backend::ReadyForQuery(match b.u8()? {
            b'I' => TxStatus::Idle,
            b'T' => TxStatus::InTransaction,
            b'E' => TxStatus::Failed,
            _ => return Err(WireError::Malformed("transaction status")),
        }),
        b'T' => Backend::RowDescription(b.items(19, |b| {
            Ok(FieldDescription {
                name: b.str()?,
                table_oid: b.u32()?,
                column: b.i16()?,
                type_oid: b.u32()?,
                type_size: b.i16()?,
                type_modifier: b.i32()?,
                format: b.i16()?,
            })
        })?),
        _ => return Err(WireError::Malformed("message type")),
    };
    b.done()?;
    Ok(Some((message, used)))
}
