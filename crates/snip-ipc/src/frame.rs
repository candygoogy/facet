//! Framing (a 4-byte little-endian length, then JSON) and decoding.

use std::io::{self, Read, Write};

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

const REQUEST_TYPES: [&str; 12] = [
    "Capture",
    "TextExtractor",
    "PinClipboard",
    "Record",
    "Pause",
    "Resume",
    "Quit",
    "SettingsChanged",
    "Screenclip",
    "Status",
    "FirstNotification",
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
        decode::<Self::Request>(body, Self::REQUEST_TYPES)
    }

    /// Decodes a reply frame body.
    fn decode_reply(body: &[u8]) -> Result<Self::Reply, IpcError> {
        decode::<Self::Reply>(body, Self::REPLY_TYPES)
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

/// Stack buffer capacity for typical small IPC frames (4-byte header + JSON body).
pub(crate) const SMALL_FRAME: usize = 512;

/// An encoded IPC frame stored inline on the stack when <= [`SMALL_FRAME`] bytes, falling
/// back to a heap `Vec<u8>` for larger messages.
#[allow(
    clippy::large_enum_variant,
    reason = "short-lived inline 512-byte stack buffer avoids heap allocation on small frames"
)]
pub(crate) enum EncodedFrame {
    Stack { buf: [u8; SMALL_FRAME], len: usize },
    Heap(Vec<u8>),
}

impl EncodedFrame {
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            EncodedFrame::Stack { buf, len } => &buf[..*len],
            EncodedFrame::Heap(v) => v.as_slice(),
        }
    }
}

/// A received IPC frame body stored inline on the stack when <= [`SMALL_FRAME`] bytes.
#[allow(
    clippy::large_enum_variant,
    reason = "short-lived inline 512-byte stack buffer avoids heap allocation on small frames"
)]
pub(crate) enum FrameBody {
    Stack { buf: [u8; SMALL_FRAME], len: usize },
    Heap(Vec<u8>),
}

impl FrameBody {
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            FrameBody::Stack { buf, len } => &buf[..*len],
            FrameBody::Heap(v) => v.as_slice(),
        }
    }
}

/// `std::io::Write` sink that stays on the stack up to [`SMALL_FRAME`] bytes (including the
/// 4-byte length prefix) and spills to a `Vec<u8>` only when a message is larger.
struct SmallFrameWriter {
    buf: [u8; SMALL_FRAME],
    len: usize,
    heap: Option<Vec<u8>>,
}

impl SmallFrameWriter {
    fn new() -> Self {
        Self {
            buf: [0u8; SMALL_FRAME],
            len: 4,
            heap: None,
        }
    }

    fn reset_payload(&mut self) {
        if let Some(v) = &mut self.heap {
            v.truncate(4);
        } else {
            self.len = 4;
        }
    }

    fn finish(mut self) -> EncodedFrame {
        if let Some(mut v) = self.heap {
            let body_len = v.len().saturating_sub(4);
            let payload_len = u32::try_from(body_len).unwrap_or(u32::MAX);
            v[..4].copy_from_slice(&payload_len.to_le_bytes());
            debug_assert!(v.len() >= 4);
            debug_assert_eq!(
                u32::from_le_bytes([v[0], v[1], v[2], v[3]]) as usize,
                body_len,
                "encoded frame header length must match body length"
            );
            debug_assert!(
                body_len <= MAX_FRAME,
                "encoded frame body length exceeds MAX_FRAME"
            );
            EncodedFrame::Heap(v)
        } else {
            let body_len = self.len.saturating_sub(4);
            let payload_len = u32::try_from(body_len).unwrap_or(u32::MAX);
            self.buf[..4].copy_from_slice(&payload_len.to_le_bytes());
            debug_assert!(self.len >= 4 && self.len <= SMALL_FRAME);
            debug_assert_eq!(
                u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize,
                body_len,
                "encoded frame header length must match body length"
            );
            debug_assert!(
                body_len <= MAX_FRAME,
                "encoded frame body length exceeds MAX_FRAME"
            );
            EncodedFrame::Stack {
                buf: self.buf,
                len: self.len,
            }
        }
    }
}

impl Write for SmallFrameWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(v) = &mut self.heap {
            v.extend_from_slice(data);
            return Ok(data.len());
        }
        if let Some(next) = self.len.checked_add(data.len())
            && next <= SMALL_FRAME
        {
            self.buf[self.len..next].copy_from_slice(data);
            self.len = next;
            return Ok(data.len());
        }
        let mut v = Vec::with_capacity(self.len.saturating_add(data.len()));
        v.extend_from_slice(&self.buf[..self.len]);
        v.extend_from_slice(data);
        self.heap = Some(v);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Any message as a frame: the length, then JSON, avoiding heap allocation for small frames.
pub(crate) fn encode_message_small<T: Serialize>(m: &T) -> EncodedFrame {
    let mut writer = SmallFrameWriter::new();
    if serde_json::to_writer(&mut writer, m).is_err() {
        writer.reset_payload();
    }
    writer.finish()
}

/// Any message as a frame: the length, then JSON.
pub(crate) fn encode_message<T: Serialize>(m: &T) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(&[0u8; 4]);
    if serde_json::to_writer(&mut out, m).is_err() {
        out.truncate(4);
    }
    let body_len = out.len() - 4;
    let len = u32::try_from(body_len).unwrap_or(u32::MAX);
    out[..4].copy_from_slice(&len.to_le_bytes());
    debug_assert_eq!(
        u32::from_le_bytes([out[0], out[1], out[2], out[3]]) as usize,
        body_len,
        "encoded frame header length must match body length"
    );
    debug_assert!(
        body_len <= MAX_FRAME,
        "encoded frame body length exceeds MAX_FRAME"
    );
    out
}

/// A request as a frame: the length, then JSON.
pub fn encode_request(r: &Request) -> Vec<u8> {
    encode_message(r)
}

/// A reply as a frame: the length, then JSON.
pub fn encode_reply(r: &Reply) -> Vec<u8> {
    encode_message(r)
}

/// Parses `body` as one of the message `types`.
fn decode<T: DeserializeOwned>(body: &[u8], types: &[&str]) -> Result<T, IpcError> {
    if let Ok(parsed) = serde_json::from_slice::<T>(body) {
        return Ok(parsed);
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| IpcError::NotJson)?;
    let known = value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| types.contains(&t));
    if !known {
        return Err(IpcError::UnknownMessage);
    }
    Err(IpcError::InvalidField(bad_field(&value)))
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
    let request = decode::<Request>(frame, &REQUEST_TYPES)?;
    if let Request::Capture { delay_seconds, .. } = request
        && !matches!(delay_seconds, 0 | 3 | 5 | 10)
    {
        return Err(IpcError::InvalidField("delay_seconds"));
    }
    Ok(request)
}

/// Decodes a frame body (without its length) into a reply.
pub fn decode_reply(frame: &[u8]) -> Result<Reply, IpcError> {
    decode::<Reply>(frame, &REPLY_TYPES)
}

/// Reads one frame body from `r` into a stack buffer when <= [`SMALL_FRAME`] bytes, or a
/// heap `Vec<u8>` otherwise. A declared length over [`MAX_FRAME`] is refused before reading.
pub(crate) fn read_frame_small(r: &mut impl Read) -> Result<FrameBody, IpcError> {
    let mut head = [0u8; 4];
    r.read_exact(&mut head).map_err(|_| IpcError::Truncated)?;
    let len = u32::from_le_bytes(head) as usize;
    if len > MAX_FRAME {
        return Err(IpcError::TooLarge);
    }
    if len <= SMALL_FRAME {
        let mut buf = [0u8; SMALL_FRAME];
        r.read_exact(&mut buf[..len])
            .map_err(|_| IpcError::Truncated)?;
        debug_assert!(len <= MAX_FRAME);
        return Ok(FrameBody::Stack { buf, len });
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).map_err(|_| IpcError::Truncated)?;
    debug_assert!(body.len() == len && len <= MAX_FRAME);
    Ok(FrameBody::Heap(body))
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
    fn first_notification_round_trips() {
        let r = Request::FirstNotification;
        assert_eq!(decode_request(&body_of(encode_request(&r))), Ok(r));
        let bad = br#"{"type":"Screenclip","on":true,"extra":1}"#;
        assert_eq!(decode_request(bad), Err(IpcError::InvalidField("fields")));
    }

    #[test]
    fn unknown_message_is_rejected() {
        let j = br#"{"type":"RunProgram","path":"calc.exe"}"#;
        assert_eq!(decode_request(j), Err(IpcError::UnknownMessage));
        assert_eq!(decode_request(b"not json"), Err(IpcError::NotJson));
    }

    #[test]
    fn small_frame_encode_and_read_use_stack_and_spill_to_heap() {
        let small = encode_message_small(&Request::FirstNotification);
        assert!(matches!(small, EncodedFrame::Stack { .. }));
        assert_eq!(
            small.as_slice(),
            encode_request(&Request::FirstNotification)
        );
        let body = read_frame_small(&mut small.as_slice()).expect("small body");
        assert!(matches!(body, FrameBody::Stack { .. }));
        assert_eq!(
            decode_request(body.as_slice()),
            Ok(Request::FirstNotification)
        );

        let large_reply = Reply::Status {
            paused: false,
            recording: false,
            hook_alive: true,
            version: "v".repeat(SMALL_FRAME + 64),
            always: Always::Off,
            failed_shortcuts: Vec::new(),
            first_run_done: true,
        };
        let large = encode_message_small(&large_reply);
        assert!(matches!(large, EncodedFrame::Heap(_)));
        assert_eq!(large.as_slice(), encode_reply(&large_reply));
        let body = read_frame_small(&mut large.as_slice()).expect("large body");
        assert!(matches!(body, FrameBody::Heap(_)));
        assert_eq!(decode_reply(body.as_slice()), Ok(large_reply));
    }
}
