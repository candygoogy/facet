//! Framing (a 4-byte little-endian length, then JSON) and decoding.

use std::io::Read;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Reply, Request, VideoReply, VideoRequest};

/// The largest frame body accepted.
pub const MAX_FRAME: usize = 64 * 1024;

/// Why a message was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcError {
    /// The declared length is over [`MAX_FRAME`].
    TooLarge,
    /// The stream ended, or failed, before the whole frame arrived.
    Truncated,
    /// The body is not JSON.
    NotJson,
    /// The body is JSON but not a message this side knows.
    UnknownMessage,
    /// A known message with a field that is missing, mistyped or out of range.
    InvalidField(&'static str),
    /// Nobody listens on the pipe, or what listens is not this user's in this session.
    NoServer,
    /// The other end did not answer in time.
    Timeout,
    /// A Windows call failed; its `HRESULT`.
    Windows(i32),
}

const REQUEST_TYPES: [&str; 10] = [
    "Capture",
    "TextExtractor",
    "Record",
    "Pause",
    "Resume",
    "Quit",
    "SettingsChanged",
    "Screenclip",
    "Status",
    "RecordingState",
];
const REPLY_TYPES: [&str; 3] = ["Ok", "Status", "Refused"];
const VIDEO_REQUEST_TYPES: [&str; 8] = [
    "Start",
    "Stop",
    "PauseRecording",
    "ResumeRecording",
    "Discard",
    "SetSound",
    "OpenClip",
    "Finish",
];
const VIDEO_REPLY_TYPES: [&str; 3] = ["Ok", "State", "Refused"];

/// One of the two message sets that travel over a pipe: Core's own, or the helper's.
pub trait Protocol: 'static {
    /// What a client sends.
    type Request: Serialize + DeserializeOwned + Send + 'static;
    /// What the server answers.
    type Reply: Serialize + DeserializeOwned + Send + 'static;
    /// The `type` names a server accepts.
    const REQUEST_TYPES: &'static [&'static str];
    /// The `type` names a client accepts.
    const REPLY_TYPES: &'static [&'static str];

    /// Decodes a request frame body, checking its fields.
    fn decode_request(body: &[u8]) -> Result<Self::Request, IpcError> {
        decode::<Self::Request>(body, Self::REQUEST_TYPES).map(|(r, _)| r)
    }

    /// Decodes a reply frame body.
    fn decode_reply(body: &[u8]) -> Result<Self::Reply, IpcError> {
        decode::<Self::Reply>(body, Self::REPLY_TYPES).map(|(r, _)| r)
    }
}

/// Core's messages: [`Request`] and [`Reply`].
pub struct CoreProtocol;

impl Protocol for CoreProtocol {
    type Request = Request;
    type Reply = Reply;
    const REQUEST_TYPES: &'static [&'static str] = &REQUEST_TYPES;
    const REPLY_TYPES: &'static [&'static str] = &REPLY_TYPES;

    fn decode_request(body: &[u8]) -> Result<Request, IpcError> {
        decode_request(body)
    }
}

/// The helper's messages: [`VideoRequest`] and [`VideoReply`].
pub struct VideoProtocol;

impl Protocol for VideoProtocol {
    type Request = VideoRequest;
    type Reply = VideoReply;
    const REQUEST_TYPES: &'static [&'static str] = &VIDEO_REQUEST_TYPES;
    const REPLY_TYPES: &'static [&'static str] = &VIDEO_REPLY_TYPES;
}

/// Any message as a frame: the length, then JSON.
pub(crate) fn encode_message<T: Serialize>(m: &T) -> Vec<u8> {
    frame(serde_json::to_vec(m).unwrap_or_default())
}

fn frame(body: Vec<u8>) -> Vec<u8> {
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// A request as a frame: the length, then JSON.
pub fn encode_request(r: &Request) -> Vec<u8> {
    frame(serde_json::to_vec(r).unwrap_or_default())
}

/// A reply as a frame: the length, then JSON.
pub fn encode_reply(r: &Reply) -> Vec<u8> {
    frame(serde_json::to_vec(r).unwrap_or_default())
}

/// Parses `body` as one of the message `types`; also returns the JSON for field checks.
fn decode<T: DeserializeOwned>(body: &[u8], types: &[&str]) -> Result<(T, Value), IpcError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| IpcError::NotJson)?;
    let known = value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| types.contains(&t));
    if !known {
        return Err(IpcError::UnknownMessage);
    }
    match serde_json::from_value(value.clone()) {
        Ok(parsed) => Ok((parsed, value)),
        Err(_) => Err(IpcError::InvalidField(bad_field(&value))),
    }
}

/// The field to blame when a known message does not parse: the delay if that is what a
/// `Capture` got wrong, otherwise a generic name.
fn bad_field(value: &Value) -> &'static str {
    let capture = value.get("type").and_then(Value::as_str) == Some("Capture");
    match value.get("delay_seconds") {
        Some(d) if capture && !d.as_u64().is_some_and(|n| n <= u64::from(u8::MAX)) => {
            "delay_seconds"
        }
        _ => "fields",
    }
}

/// Decodes a frame body (without its length) into a request.
pub fn decode_request(frame: &[u8]) -> Result<Request, IpcError> {
    let (request, _) = decode::<Request>(frame, &REQUEST_TYPES)?;
    if let Request::Capture { delay_seconds, .. } = request
        && !matches!(delay_seconds, 0 | 3 | 5 | 10)
    {
        return Err(IpcError::InvalidField("delay_seconds"));
    }
    Ok(request)
}

/// Decodes a frame body (without its length) into a reply.
pub fn decode_reply(frame: &[u8]) -> Result<Reply, IpcError> {
    decode::<Reply>(frame, &REPLY_TYPES).map(|(r, _)| r)
}

/// Reads one frame body from `r`. A declared length over [`MAX_FRAME`] is refused before
/// the body is read or allocated.
pub fn read_frame(r: &mut impl Read) -> Result<Vec<u8>, IpcError> {
    let mut head = [0u8; 4];
    r.read_exact(&mut head).map_err(|_| IpcError::Truncated)?;
    let len = u32::from_le_bytes(head) as usize;
    if len > MAX_FRAME {
        return Err(IpcError::TooLarge);
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).map_err(|_| IpcError::Truncated)?;
    Ok(body)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::Always;

    fn body_of(bytes: Vec<u8>) -> Vec<u8> {
        read_frame(&mut bytes.as_slice()).expect("frame")
    }

    #[test]
    fn the_helper_refuses_core_s_messages() {
        // The other way round: tests/video.rs, `core_decoder_refuses_a_video_request`.
        assert_eq!(
            VideoProtocol::decode_request(br#"{"type":"Status"}"#),
            Err(IpcError::UnknownMessage)
        );
    }

    #[test]
    fn reply_round_trips() {
        let r = Reply::Status {
            paused: false,
            recording: true,
            hook_alive: true,
            version: "1".into(),
            always: Always::NeedsUserStep { step: "x".into() },
            failed_shortcuts: vec!["a".into()],
            first_run_done: true,
        };
        assert_eq!(decode_reply(&body_of(encode_reply(&r))), Ok(r));
    }

    #[test]
    fn bad_delay_is_rejected() {
        let j = br#"{"type":"Capture","mode":null,"delay_seconds":7}"#;
        assert_eq!(
            decode_request(j),
            Err(IpcError::InvalidField("delay_seconds"))
        );
        let j = br#"{"type":"Capture","mode":null,"delay_seconds":300}"#;
        assert_eq!(
            decode_request(j),
            Err(IpcError::InvalidField("delay_seconds"))
        );
    }

    #[test]
    fn unknown_message_is_rejected() {
        let j = br#"{"type":"RunProgram","path":"calc.exe"}"#;
        assert_eq!(decode_request(j), Err(IpcError::UnknownMessage));
        assert_eq!(decode_request(b"not json"), Err(IpcError::NotJson));
    }
}
