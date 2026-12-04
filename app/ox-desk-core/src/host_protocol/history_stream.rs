//! Large history frames on the native paired client's local socket adapter.
//! Each block is a big-endian u32 length followed by its bytes. A short block
//! ends the frame, including a zero-length block after an exact multiple.
use super::Server;
use std::io::{self, BufRead, BufReader, Read};

pub const BLOCK_BYTES: usize = 256 * 1024;
/// Outside UTF-8, so an ordinary JSON frame cannot start with this byte.
pub const MARKER: u8 = 0xff;

pub(super) fn read(input: &mut impl BufRead) -> io::Result<Server> {
    input.consume(1);
    // Buffer above Blocks as well: the JSON decoder reads individual bytes.
    let reader = BufReader::new(Blocks {
        input,
        remaining: 0,
        last: false,
    });
    let frame = serde_json::from_reader(reader)?;
    match frame {
        Server::Snapshot { .. } | Server::Delta { .. } => Ok(frame),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected streamed history frame",
        )),
    }
}

struct Blocks<'a, R> {
    input: &'a mut R,
    remaining: usize,
    last: bool,
}

impl<R: Read> Read for Blocks<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            if self.last {
                return Ok(0);
            }
            let mut size = [0; 4];
            self.input.read_exact(&mut size)?;
            self.remaining = u32::from_be_bytes(size) as usize;
            if self.remaining > BLOCK_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Oversized history block",
                ));
            }
            self.last = self.remaining < BLOCK_BYTES;
            if self.remaining == 0 {
                return Ok(0);
            }
        }
        let len = self.remaining.min(out.len());
        self.input.read_exact(&mut out[..len])?;
        self.remaining -= len;
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_protocol::read_frame;

    fn block(wire: &mut Vec<u8>, bytes: &[u8]) {
        wire.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        wire.extend_from_slice(bytes);
    }

    #[test]
    fn a_complete_json_value_still_needs_its_final_block() {
        let mut snapshot =
            br#"{"type":"snapshot","cursor":{"epoch":"boot","seq":7},"scopes":[]}"#.to_vec();
        snapshot.resize(BLOCK_BYTES, b' ');
        let mut wire = vec![MARKER];
        block(&mut wire, &snapshot);
        assert!(
            read_frame(&mut wire.as_slice()).is_err(),
            "missing final block"
        );

        block(&mut wire, &[]);
        wire.extend_from_slice(b"{\"type\":\"ack\",\"id\":\"next\"}\n");
        let mut input = wire.as_slice();
        assert!(
            matches!(read_frame(&mut input).unwrap(), Server::Snapshot { cursor, .. } if cursor.seq == 7)
        );
        assert!(matches!(read_frame(&mut input).unwrap(), Server::Ack { id } if id == "next"));
    }

    #[test]
    fn a_delta_can_split_inside_a_character_and_must_finish_its_declared_block() {
        let mut first = br#"{"type":"delta","cursor":{"epoch":""#.to_vec();
        first.resize(BLOCK_BYTES - 1, b'a');
        first.push(0xc3);
        let mut wire = vec![MARKER];
        block(&mut wire, &first);
        block(&mut wire, b"\xa9\",\"seq\":2},\"scope\":{\"project\":\"/p\",\"route\":{\"runtime\":\"codex\",\"billing\":\"subscription\"}},\"changes\":[]}");
        assert!(
            matches!(read_frame(&mut wire.as_slice()).unwrap(), Server::Delta { cursor, .. } if cursor.epoch.ends_with('é'))
        );
        wire.pop();
        assert!(read_frame(&mut wire.as_slice()).is_err());
    }
}
