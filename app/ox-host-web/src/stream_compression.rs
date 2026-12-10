//! One zstd stream per socket direction, flushed at every message.
//!
//! Each WebSocket message carries the next piece of a single zstd frame that
//! lasts as long as the socket, so a small delta can refer back to the
//! snapshot and the deltas before it. A flush ends every message, so the
//! receiver decodes each message completely without waiting for the next.
use std::io;
#[cfg(any(feature = "server", test))]
use zstd::stream::raw::{CParameter, Encoder};
use zstd::stream::raw::{DParameter, Decoder, InBuffer, Operation, OutBuffer};

/// The session socket's opt-in. The host answers with the same header when
/// it compresses, and refuses a client that does not ask.
pub(crate) const HEADER: &str = "x-ox-compression";
pub(crate) const ZSTD: &str = "zstd";
/// A 4 MiB window. On a captured 4.8 MB snapshot with 6 minutes of deltas it
/// gave 646 KB, against 717 KB with 2 MiB and 629 KB with 8 MiB, and it is
/// the most either end keeps per socket.
const WINDOW_LOG: u32 = 22;
/// zstd's default level. Level 1 gave 900 KB on the same capture.
#[cfg(any(feature = "server", test))]
const LEVEL: i32 = 3;
/// How much input one step compresses before the bridge lets other
/// connections run. The session host's remote server is single-threaded.
#[cfg(any(feature = "server", test))]
pub(crate) const STEP_BYTES: usize = 256 * 1024;
const SCRATCH_BYTES: usize = 64 * 1024;
/// What the decoder asks for next at a block boundary inside a frame.
const BLOCK_HEADER_BYTES: usize = 3;

#[cfg(any(feature = "server", test))]
pub(crate) struct Compressor {
    encoder: Encoder<'static>,
    scratch: Box<[u8]>,
}

#[cfg(any(feature = "server", test))]
impl Compressor {
    pub(crate) fn new() -> io::Result<Self> {
        let mut encoder = Encoder::new(LEVEL)?;
        encoder.set_parameter(CParameter::WindowLog(WINDOW_LOG))?;
        encoder.set_parameter(CParameter::ChecksumFlag(false))?;
        Ok(Self {
            encoder,
            scratch: vec![0; SCRATCH_BYTES].into_boxed_slice(),
        })
    }

    /// Add bytes to the current message.
    pub(crate) fn write(&mut self, input: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
        let mut input = InBuffer::around(input);
        while input.pos() < input.src.len() {
            let mut output = OutBuffer::around(&mut self.scratch[..]);
            self.encoder.run(&mut input, &mut output)?;
            let written = output.pos();
            out.extend_from_slice(&self.scratch[..written]);
        }
        Ok(())
    }

    /// End the current message: everything written so far decodes from `out`.
    pub(crate) fn flush(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
        loop {
            let mut output = OutBuffer::around(&mut self.scratch[..]);
            let remaining = self.encoder.flush(&mut output)?;
            let written = output.pos();
            out.extend_from_slice(&self.scratch[..written]);
            if remaining == 0 {
                return Ok(());
            }
        }
    }

    /// One whole message.
    pub(crate) fn message(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(input.len() / 4 + 64);
        self.write(input, &mut out)?;
        self.flush(&mut out)?;
        Ok(out)
    }
}

pub(crate) struct Decompressor {
    decoder: Decoder<'static>,
    scratch: Box<[u8]>,
}

impl Decompressor {
    pub(crate) fn new() -> io::Result<Self> {
        let mut decoder = Decoder::new()?;
        // A stream that declares a larger window is refused, not allocated.
        decoder.set_parameter(DParameter::WindowLogMax(WINDOW_LOG))?;
        Ok(Self {
            decoder,
            scratch: vec![0; SCRATCH_BYTES].into_boxed_slice(),
        })
    }

    /// Decode one message. Damaged input is an error; output over `limit` is
    /// an error before more of it is held.
    pub(crate) fn message(&mut self, input: &[u8], limit: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut input = InBuffer::around(input);
        loop {
            let mut output = OutBuffer::around(&mut self.scratch[..]);
            let hint = self.decoder.run(&mut input, &mut output)?;
            let written = output.pos();
            if out.len() + written > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Oversized compressed message",
                ));
            }
            out.extend_from_slice(&self.scratch[..written]);
            // A partly filled output means the decoder holds nothing more it
            // could produce from the input so far.
            if input.pos() == input.src.len() && written < self.scratch.len() {
                // The sender flushed, so the next thing the decoder expects
                // is a block header. Anything else is a cut message.
                if hint != BLOCK_HEADER_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Truncated compressed message",
                    ));
                }
                return Ok(out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_message_decodes_alone_and_later_messages_reuse_earlier_ones() {
        let mut compressor = Compressor::new().unwrap();
        let mut decompressor = Decompressor::new().unwrap();
        let state = format!(
            "{{\"type\":\"delta\",\"state\":\"{}\"}}\n",
            noise(20_000)
                .iter()
                .map(|b| (b % 10).to_string())
                .collect::<String>()
        );
        let first = compressor.message(state.as_bytes()).unwrap();
        let second = compressor.message(state.as_bytes()).unwrap();
        assert!(
            second.len() * 20 < first.len(),
            "{} {}",
            first.len(),
            second.len()
        );
        let small = compressor.message(b"{\"type\":\"ack\"}\n").unwrap();
        for (message, plain) in [
            (&first, state.as_bytes()),
            (&second, state.as_bytes()),
            (&small, b"{\"type\":\"ack\"}\n".as_slice()),
        ] {
            assert_eq!(decompressor.message(message, 1 << 20).unwrap(), plain);
        }
    }

    #[test]
    fn output_larger_than_one_scratch_buffer_is_complete() {
        let mut compressor = Compressor::new().unwrap();
        let mut decompressor = Decompressor::new().unwrap();
        let big = vec![b'x'; SCRATCH_BYTES * 5 + 3];
        let message = compressor.message(&big).unwrap();
        assert_eq!(decompressor.message(&message, big.len()).unwrap(), big);
        let mut decompressor = Decompressor::new().unwrap();
        assert!(decompressor.message(&message, big.len() - 1).is_err());
    }

    #[test]
    fn damaged_or_cut_input_is_an_error() {
        let mut compressor = Compressor::new().unwrap();
        let text = noise(20_000);
        let first = compressor.message(&text).unwrap();
        let second = compressor.message(&text).unwrap();
        assert!(
            Decompressor::new()
                .unwrap()
                .message(&[0x55; 64], 1 << 20)
                .is_err()
        );
        for cut in [1, 2, 4, 100] {
            let mut decompressor = Decompressor::new().unwrap();
            assert!(
                decompressor
                    .message(&first[..first.len() - cut], 1 << 20)
                    .is_err()
            );
            let mut decompressor = Decompressor::new().unwrap();
            decompressor.message(&first, 1 << 20).unwrap();
            let cut = cut.min(second.len() - 1);
            assert!(
                decompressor
                    .message(&second[..second.len() - cut], 1 << 20)
                    .is_err()
            );
        }
        let mut decompressor = Decompressor::new().unwrap();
        let mut flipped = first.clone();
        let middle = flipped.len() / 2;
        flipped[middle] ^= 0xff;
        assert!(
            decompressor
                .message(&flipped, 1 << 20)
                .is_err_or_differs(&text)
        );
    }

    /// Bytes no shorter stream describes.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    trait ErrOrDiffers {
        fn is_err_or_differs(&self, expected: &[u8]) -> bool;
    }
    impl ErrOrDiffers for io::Result<Vec<u8>> {
        fn is_err_or_differs(&self, expected: &[u8]) -> bool {
            self.as_ref().map_or(true, |out| out != expected)
        }
    }
}
