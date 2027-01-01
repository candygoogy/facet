//! Properties of decoding and framing over arbitrary input.

use proptest::prelude::*;
use snip_ipc::{
    IpcError, MAX_FRAME, Protocol, Request, VideoProtocol, decode_reply, decode_request,
    encode_request, read_frame,
};
use snip_settings::ModeName;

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
}

/// Small deterministic SplitMix64 generator for fast, reproducible invariant checks.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_i64(&mut self) -> i64 {
        self.next_u64() as i64
    }

    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }
}
