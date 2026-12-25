//! What crosses a connection: one hello each way, then JSON-RPC shaped messages.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tsk_domain::domain::EnvId;

/// The protocol versions this tsk speaks. Raise `max` for a change an older peer cannot read,
/// and `min` only when dropping support for one.
pub const PROTOCOL: ProtocolRange = ProtocolRange { min: 1, max: 1 };

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

impl ProtocolRange {
    /// The newest version both sides speak.
    pub fn common(self, other: Self) -> Option<u32> {
        let version = self.max.min(other.max);
        (version >= self.min.max(other.min)).then_some(version)
    }
}

impl std::fmt::Display for ProtocolRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.min == self.max {
            write!(f, "{}", self.min)
        } else {
            write!(f, "{} to {}", self.min, self.max)
        }
    }
}

/// The first message each side sends. Unknown fields are ignored, so any later version can
/// still be told apart by its `protocol`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: ProtocolRange,
    /// The tsk version, for people.
    pub tsk: String,
    /// Which machine's tsk this is.
    pub machine_id: EnvId,
    /// The requests this side answers.
    #[serde(default)]
    pub methods: Vec<String>,
}

impl Hello {
    /// This tsk's hello.
    pub fn new(machine_id: EnvId, methods: &[&str]) -> Self {
        Self {
            protocol: PROTOCOL,
            tsk: env!("CARGO_PKG_VERSION").to_string(),
            machine_id,
            methods: methods.iter().map(|method| method.to_string()).collect(),
        }
    }
}

/// The hello's wrapper: its one key tells tsk from anything else that prints JSON.
#[derive(Serialize, Deserialize)]
pub(crate) struct HelloFrame {
    pub(crate) tsk_hello: Hello,
}

/// A refused request: a stable code, and a message for people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
}

impl RpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The answer to a request this side does not serve.
    pub fn unknown_method(method: &str) -> Self {
        Self::new("unknown-method", format!("{method} is not served here"))
    }
}

/// One message after the hellos.
#[derive(Debug, PartialEq)]
pub(crate) enum Message {
    Request {
        id: u64,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: u64,
        result: Result<Value, RpcError>,
    },
}

#[derive(Serialize, Deserialize)]
struct Wire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    params: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    result: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

impl Message {
    pub(crate) fn encode(self) -> Vec<u8> {
        let mut wire = Wire {
            id: None,
            method: None,
            params: Value::Null,
            result: Value::Null,
            error: None,
        };
        match self {
            Self::Request { id, method, params } => {
                wire.id = Some(id);
                wire.method = Some(method);
                wire.params = params;
            }
            Self::Notification { method, params } => {
                wire.method = Some(method);
                wire.params = params;
            }
            Self::Response { id, result } => {
                wire.id = Some(id);
                match result {
                    Ok(result) => wire.result = result,
                    Err(error) => wire.error = Some(error),
                }
            }
        }
        serde_json::to_vec(&wire).expect("a message is serializable")
    }

    pub(crate) fn decode(frame: &[u8]) -> Result<Self, String> {
        let wire: Wire = serde_json::from_slice(frame).map_err(|error| error.to_string())?;
        match (wire.id, wire.method) {
            (Some(id), Some(method)) => Ok(Self::Request {
                id,
                method,
                params: wire.params,
            }),
            (None, Some(method)) => Ok(Self::Notification {
                method,
                params: wire.params,
            }),
            (Some(id), None) => Ok(Self::Response {
                id,
                result: wire.error.map_or(Ok(wire.result), Err),
            }),
            (None, None) => Err("a message has neither an id nor a method".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_meet_at_the_newest_common_one() {
        let range = |min, max| ProtocolRange { min, max };
        assert_eq!(range(1, 3).common(range(2, 5)), Some(3));
        assert_eq!(range(2, 5).common(range(1, 3)), Some(3));
        assert_eq!(range(1, 1).common(range(2, 5)), None);
        assert_eq!(range(2, 5).common(range(1, 1)), None);
    }

    #[test]
    fn messages_read_back_and_never_hold_a_raw_newline() {
        let messages = || {
            [
                Message::Request {
                    id: 7,
                    method: "ping".into(),
                    params: json!({"text": "a\nb"}),
                },
                Message::Notification {
                    method: "changed".into(),
                    params: Value::Null,
                },
                Message::Response {
                    id: 7,
                    result: Ok(json!(["a\r\nb"])),
                },
                Message::Response {
                    id: 8,
                    result: Ok(Value::Null),
                },
                Message::Response {
                    id: 9,
                    result: Err(RpcError::unknown_method("x")),
                },
            ]
        };
        for (sent, expected) in messages().into_iter().zip(messages()) {
            let frame = sent.encode();
            assert!(!frame.contains(&b'\n'));
            assert_eq!(Message::decode(&frame), Ok(expected));
        }
        assert!(Message::decode(b"{}").is_err());
        assert!(Message::decode(b"7").is_err());
    }

    #[test]
    fn a_later_versions_hello_still_reads() {
        let hello: HelloFrame = serde_json::from_value(json!({
            "tsk_hello": {
                "protocol": {"min": 4, "max": 9, "draft": true},
                "tsk": "9.0.0",
                "machine_id": "devbox-664a1c4a",
                "later": 1,
            }
        }))
        .expect("hello");
        assert_eq!(hello.tsk_hello.protocol.common(PROTOCOL), None);
    }
}
