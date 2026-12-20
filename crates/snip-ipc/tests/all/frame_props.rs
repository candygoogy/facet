//! Properties of decoding and framing over arbitrary input.

use proptest::prelude::*;
use snip_ipc::{
    IpcError, MAX_FRAME, Protocol, Request, VideoProtocol, decode_reply, decode_request,
    encode_request, read_frame,
};
use snip_settings::ModeName;

fn mode() -> impl Strategy<Value = Option<ModeName>> {
    prop_oneof![
        Just(None),
        Just(Some(ModeName::Rectangle)),
        Just(Some(ModeName::Window)),
        Just(Some(ModeName::FullScreen)),
        Just(Some(ModeName::Freeform)),
    ]
}

fn request() -> impl Strategy<Value = Request> {
    prop_oneof![
        (mode(), prop_oneof![Just(0u8), Just(3), Just(5), Just(10)]).prop_map(
            |(mode, delay_seconds)| Request::Capture {
                mode,
                delay_seconds
            }
        ),
        Just(Request::TextExtractor),
        Just(Request::PinClipboard),
        mode().prop_map(|mode| Request::Record { mode }),
        Just(Request::Pause),
        Just(Request::Resume),
        Just(Request::Quit),
        Just(Request::SettingsChanged),
        any::<bool>().prop_map(|on| Request::Screenclip { on }),
        Just(Request::Status),
        Just(Request::FirstNotification),
    ]
}

/// Yields its bytes, and counts how many it handed out.
struct Counting<'a>(&'a [u8], usize);

impl std::io::Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.len().min(buf.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        self.1 += n;
        Ok(n)
    }
}

proptest! {
    #[test]
    fn decoders_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode_request(&bytes);
        let _ = decode_reply(&bytes);
        let _ = VideoProtocol::decode_request(&bytes);
        let _ = VideoProtocol::decode_reply(&bytes);
    }

    #[test]
    fn read_frame_reads_exactly_its_frame(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
        len in prop_oneof![any::<u32>(), 0u32..600],
    ) {
        let mut input = len.to_le_bytes().to_vec();
        input.extend_from_slice(&bytes);
        let mut r = Counting(&input, 0);
        let got = read_frame(&mut r);
        let len = len as usize;
        if len > MAX_FRAME {
            // Refused from the length alone: nothing of the body is read or allocated.
            prop_assert_eq!(got, Err(IpcError::TooLarge));
            prop_assert!(r.1 <= 4, "read past the length of an oversized frame");
        } else if bytes.len() < len {
            prop_assert_eq!(got, Err(IpcError::Truncated));
        } else {
            prop_assert_eq!(got, Ok(bytes[..len].to_vec()));
        }
    }

    #[test]
    fn requests_round_trip(r in request()) {
        let bytes = encode_request(&r);
        let body = read_frame(&mut bytes.as_slice()).unwrap_or_default();
        prop_assert_eq!(decode_request(&body), Ok(r));
    }
}
