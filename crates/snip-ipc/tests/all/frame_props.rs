//! Properties of decoding and framing over arbitrary input.

use proptest::prelude::*;
use snip_ipc::{IpcError, MAX_FRAME, read_frame};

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
