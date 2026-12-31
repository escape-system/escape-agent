use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::super::error::AcpError;
use super::{JSONRPC_VERSION, MAX_FRAME_BYTES};

/// Request identifier: a number or a string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// Numeric id.
    Number(i64),
    /// String id.
    String(String),
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(value) => write!(f, "{value}"),
            Self::String(value) => write!(f, "{value:?}"),
        }
    }
}

/// A JSON-RPC request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Protocol literal.
    pub jsonrpc: String,
    /// Request id.
    pub id: RequestId,
    /// Method name.
    pub method: String,
    /// Raw parameters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Request {
    /// Builds a request with the correct protocol literal.
    #[must_use]
    pub fn new(id: RequestId, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    /// Protocol literal.
    pub jsonrpc: String,
    /// Method name.
    pub method: String,
    /// Raw parameters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    /// Builds a notification with the correct protocol literal.
    #[must_use]
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcErrorObject {
    /// Error code.
    pub code: i64,
    /// Human-readable message.
    pub message: String,
    /// Additional data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// A JSON-RPC response carrying exactly one of `result` or `error`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Protocol literal.
    pub jsonrpc: String,
    /// Id of the request being answered.
    pub id: RequestId,
    /// Success payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Failure payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcErrorObject>,
}

impl Response {
    /// Successful response.
    #[must_use]
    pub fn success(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Error response.
    #[must_use]
    pub fn failure(id: RequestId, error: RpcErrorObject) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Any incoming JSON-RPC message.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// The agent calls a client method.
    Request(Request),
    /// A one-way notification.
    Notification(Notification),
    /// The answer to a client request.
    Response(Response),
}

impl Incoming {
    /// Parses one JSON line into a typed message.
    pub fn parse(text: &str) -> Result<Self, AcpError> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| AcpError::Protocol(error.to_string()))?;
        Self::from_value(value)
    }

    /// Classifies an already parsed JSON value.
    pub fn from_value(value: Value) -> Result<Self, AcpError> {
        let Value::Object(object) = &value else {
            return Err(AcpError::Protocol(
                "message is not a JSON object".to_owned(),
            ));
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
            return Err(AcpError::Protocol(
                "message is missing jsonrpc \"2.0\"".to_owned(),
            ));
        }
        let has_method = object.contains_key("method");
        let has_id = object.get("id").is_some_and(|id| !id.is_null());
        match (has_method, has_id) {
            (true, true) => serde_json::from_value(value)
                .map(Self::Request)
                .map_err(|error| AcpError::Protocol(error.to_string())),
            (true, false) => serde_json::from_value(value)
                .map(Self::Notification)
                .map_err(|error| AcpError::Protocol(error.to_string())),
            (false, true) => {
                let response: Response = serde_json::from_value(value)
                    .map_err(|error| AcpError::Protocol(error.to_string()))?;
                if response.result.is_none() && response.error.is_none() {
                    return Err(AcpError::Protocol(
                        "response has neither result nor error".to_owned(),
                    ));
                }
                Ok(Self::Response(response))
            }
            (false, false) => Err(AcpError::Protocol(
                "message is neither request, notification nor response".to_owned(),
            )),
        }
    }

    /// Serializes the message as one JSON line without the trailing newline.
    pub fn to_line(&self) -> Result<Vec<u8>, AcpError> {
        let value = match self {
            Self::Request(request) => serde_json::to_value(request)?,
            Self::Notification(notification) => serde_json::to_value(notification)?,
            Self::Response(response) => serde_json::to_value(response)?,
        };
        Ok(serde_json::to_vec(&value)?)
    }
}

/// Incremental newline-delimited decoder with a hard frame cap.
#[derive(Debug, Default)]
pub struct NewlineDecoder {
    buffer: Vec<u8>,
    discarding: bool,
}

impl NewlineDecoder {
    /// Creates an empty decoder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds bytes and returns complete frames plus at most one cap error.
    ///
    /// An oversized frame is discarded through its newline so the stream stays
    /// usable.
    pub fn feed(&mut self, mut chunk: &[u8]) -> (Vec<Vec<u8>>, Option<AcpError>) {
        let mut frames = Vec::new();
        let mut error = None;
        while !chunk.is_empty() {
            if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                let segment = &chunk[..pos];
                chunk = &chunk[pos + 1..];
                if self.discarding {
                    self.discarding = false;
                    self.buffer.clear();
                    continue;
                }
                if self.buffer.len().saturating_add(segment.len()) > MAX_FRAME_BYTES {
                    self.buffer.clear();
                    if error.is_none() {
                        error = Some(AcpError::Protocol(
                            "ACP frame exceeded the 16 MiB limit".to_owned(),
                        ));
                    }
                    continue;
                }
                let mut frame = if self.buffer.is_empty() {
                    segment.to_vec()
                } else {
                    self.buffer.reserve(segment.len());
                    self.buffer.extend_from_slice(segment);
                    std::mem::take(&mut self.buffer)
                };
                if frame.last() == Some(&b'\r') {
                    frame.pop();
                }
                if !frame.is_empty() {
                    frames.push(frame);
                }
            } else {
                if !self.discarding {
                    if self.buffer.len().saturating_add(chunk.len()) > MAX_FRAME_BYTES {
                        self.buffer.clear();
                        self.discarding = true;
                        if error.is_none() {
                            error = Some(AcpError::Protocol(
                                "ACP frame exceeded the 16 MiB limit".to_owned(),
                            ));
                        }
                    } else {
                        self.buffer.reserve(chunk.len());
                        self.buffer.extend_from_slice(chunk);
                    }
                }
                break;
            }
        }
        (frames, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newline_decoder_handles_split_crlf_and_oversized_frames() {
        let mut dec = NewlineDecoder::new();
        let (frames, err) = dec.feed(b"{\"a\":1}\r\n\n{\"b\":");
        assert!(err.is_none());
        assert_eq!(frames, vec![b"{\"a\":1}".to_vec()]);

        let (frames, err) = dec.feed(b"2}\n");
        assert!(err.is_none());
        assert_eq!(frames, vec![b"{\"b\":2}".to_vec()]);

        let huge = vec![b'x'; MAX_FRAME_BYTES + 16];
        let (frames, err) = dec.feed(&huge);
        assert!(frames.is_empty());
        assert!(err.is_some());

        let (frames, err) = dec.feed(b"still-discarded\n{\"ok\":true}\r\n");
        assert!(err.is_none());
        assert_eq!(frames, vec![b"{\"ok\":true}".to_vec()]);
    }
}
