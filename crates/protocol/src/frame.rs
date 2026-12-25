//! Length-prefixed frames: a little-endian `u32` length, then a postcard body.

use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, Read};

/// Largest accepted frame body.
pub const MAX_FRAME: usize = 64 * 1024 * 1024;

/// Encodes one message, header included.
pub fn encode<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let mut buf = postcard::to_extend(msg, vec![0u8; 4]).map_err(|e| invalid(e.to_string()))?;
    let len = buf.len() - 4;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("message of {len} bytes exceeds the {MAX_FRAME} byte limit"),
        ));
    }
    buf[..4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(buf)
}

/// Reads one message. Returns `None` when the stream ends between frames.
pub fn read<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<Option<T>> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(invalid(format!(
            "frame of {len} bytes exceeds the {MAX_FRAME} byte limit"
        )));
    }
    // The buffer grows with the data that arrives, not with the claimed length.
    let mut body = Vec::with_capacity(len.min(64 * 1024));
    r.take(len as u64).read_to_end(&mut body)?;
    if body.len() < len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    match postcard::take_from_bytes(&body) {
        Ok((msg, [])) => Ok(Some(msg)),
        Ok(_) => Err(invalid("trailing bytes in frame".into())),
        Err(e) => Err(invalid(e.to_string())),
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientMsg, HostMsg};

    /// Hands out at most `.1` bytes per read.
    struct Trickle<'a>(&'a [u8], usize);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn split_reads_reassemble() {
        let msgs = [
            ClientMsg::Hello { version: 7 },
            ClientMsg::Input {
                id: u64::MAX,
                data: (0..=255).cycle().take(5000).collect(),
            },
            ClientMsg::SetLayout {
                json: "{\"한글\":1}".into(),
            },
            ClientMsg::List,
        ];
        let bytes: Vec<u8> = msgs.iter().flat_map(|m| encode(m).unwrap()).collect();
        for step in [1, 2, 3, 5, 4096, usize::MAX] {
            let mut r = Trickle(&bytes, step);
            for m in &msgs {
                assert_eq!(read::<ClientMsg>(&mut r).unwrap().as_ref(), Some(m));
            }
            assert!(read::<ClientMsg>(&mut r).unwrap().is_none());
        }
    }

    #[test]
    fn oversized_frames_are_rejected_both_ways() {
        let mut bytes = ((MAX_FRAME + 1) as u32).to_le_bytes().to_vec();
        bytes.extend([0; 64]);
        let e = read::<HostMsg>(&mut &bytes[..]).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);

        let big = ClientMsg::Input {
            id: 1,
            data: vec![0; MAX_FRAME],
        };
        assert_eq!(
            encode(&big).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn truncated_and_malformed_frames_are_errors() {
        let bytes = encode(&ClientMsg::Hello { version: 1 }).unwrap();
        for cut in 1..bytes.len() {
            let e = read::<ClientMsg>(&mut &bytes[..cut]).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "cut at {cut}");
        }
        // Unknown variant, then trailing garbage inside the frame.
        assert!(read::<ClientMsg>(&mut &[1, 0, 0, 0, 0x7f][..]).is_err());
        assert!(read::<ClientMsg>(&mut &[2, 0, 0, 0, 1, 0][..]).is_err());
    }
}
