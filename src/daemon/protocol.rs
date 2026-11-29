//! Newline-delimited JSON protocol shared by the daemon and CLI.
//!
//! Each connection carries independent requests. A request is one JSON object
//! terminated by `\n`; replies and asynchronous progress events use the same
//! frame shape. `version` is deliberately explicit so a stale CLI fails with a
//! comprehensible protocol error instead of misreading a newer daemon.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, Write};

pub const PROTOCOL_VERSION: u32 = 3;
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub id: String,
    pub version: u32,
    pub command: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErrorObject {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventObject {
    pub name: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Frame {
    pub id: String,
    pub version: u32,
    #[serde(rename = "type")]
    pub kind: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<EventObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorObject>,
    #[serde(default)]
    pub payload: Value,
}

impl Frame {
    pub fn response(id: &str, payload: Value) -> Self {
        Self {
            id: id.to_string(),
            version: PROTOCOL_VERSION,
            kind: "response".into(),
            ok: true,
            event: None,
            error: None,
            payload,
        }
    }

    pub fn error(id: &str, code: &str, message: impl Into<String>, hint: Option<String>) -> Self {
        Self {
            id: id.to_string(),
            version: PROTOCOL_VERSION,
            kind: "response".into(),
            ok: false,
            event: None,
            error: Some(ErrorObject {
                code: code.into(),
                message: message.into(),
                retryable: matches!(code, "timeout" | "unavailable"),
                hint,
            }),
            payload: Value::Null,
        }
    }

    pub fn event(id: &str, name: &str, data: Value) -> Self {
        Self {
            id: id.to_string(),
            version: PROTOCOL_VERSION,
            kind: "event".into(),
            ok: true,
            event: Some(EventObject {
                name: name.into(),
                data,
            }),
            error: None,
            payload: Value::Null,
        }
    }
}

pub fn write_json_line<W: Write>(mut w: W, value: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    if line.len() + 1 > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()
}

pub fn read_json_line<R: BufRead, T: for<'de> Deserialize<'de>>(
    r: &mut R,
) -> std::io::Result<Option<T>> {
    let mut line = Vec::new();
    loop {
        let byte = {
            let buf = r.fill_buf()?;
            if buf.is_empty() {
                if line.is_empty() {
                    return Ok(None);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "unterminated frame",
                ));
            }
            let b = buf[0];
            r.consume(1);
            b
        };
        if byte == b'\n' {
            if line.len() > MAX_FRAME {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "frame too large",
                ));
            }
            return serde_json::from_slice(&line)
                .map(Some)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e));
        }
        line.push(byte);
        if line.len() > MAX_FRAME {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "frame too large",
            ));
        }
    }
}

pub fn exit_code(code: &str) -> i32 {
    match code {
        "ok" => 0,
        "invalid_request" | "invalid_argument" | "unsupported" | "bad_protocol" => 2,
        "interaction_required" | "authentication_required" | "encryption_password_required" => 3,
        "not_found" => 4,
        "conflict" | "confirmation_required" => 5,
        "timeout" | "unavailable" => 6,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::BufReader;

    #[test]
    fn round_trip_frame() {
        let frame = Frame::response("r1", json!({"answer": 42}));
        let mut bytes = Vec::new();
        write_json_line(&mut bytes, &frame).unwrap();
        assert!(bytes.ends_with(b"\n"));
        let mut reader = BufReader::new(bytes.as_slice());
        let got: Frame = read_json_line(&mut reader).unwrap().unwrap();
        assert_eq!(got, frame);
    }

    #[test]
    fn error_exit_mapping_is_stable() {
        assert_eq!(exit_code("invalid_request"), 2);
        assert_eq!(exit_code("authentication_required"), 3);
        assert_eq!(exit_code("not_found"), 4);
        assert_eq!(exit_code("confirmation_required"), 5);
        assert_eq!(exit_code("timeout"), 6);
        assert_eq!(exit_code("operation_failed"), 1);
    }

    #[test]
    fn eof_is_clean_end() {
        let mut reader = BufReader::new(&b""[..]);
        let got: Option<Request> = read_json_line(&mut reader).unwrap();
        assert!(got.is_none());
    }

    #[test]
    fn malformed_frame_is_invalid_data() {
        let mut reader = BufReader::new(&b"not json\n"[..]);
        let err = read_json_line::<_, Request>(&mut reader).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}
