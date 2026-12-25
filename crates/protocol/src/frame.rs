//! Length-prefixed frames: a little-endian `u32` length, then a postcard body.

use crate::{HostMsg, SessionId};
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, Read};

/// Largest accepted frame body.
pub const MAX_FRAME: usize = 64 * 1024 * 1024;

/// Encodes one message, header included.
pub fn encode<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    finish(postcard::to_extend(msg, vec![0u8; 4]).map_err(|e| invalid(e.to_string()))?)
}

/// Fills in the header that `buf` starts with.
fn finish(mut buf: Vec<u8>) -> io::Result<Vec<u8>> {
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

/// Position of `Output` in `HostMsg`, which is how postcard names it.
const OUTPUT: u8 = 4;

/// Encodes `HostMsg::Output`, byte for byte as `encode` does, but copies the data in one
/// piece rather than through serde, which goes byte by byte.
pub fn encode_output(id: SessionId, seq: u64, data: &[u8]) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(data.len() + 40);
    buf.extend_from_slice(&[0; 4]);
    buf.push(OUTPUT);
    for n in [id, seq, data.len() as u64] {
        put_varint(&mut buf, n);
    }
    buf.extend_from_slice(data);
    finish(buf)
}

fn put_varint(buf: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        buf.push(n as u8 | 0x80);
        n >>= 7;
    }
    buf.push(n as u8);
}

fn take_varint(buf: &[u8], at: &mut usize) -> Option<u64> {
    let mut n = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *buf.get(*at)?;
        *at += 1;
        // The tenth byte has room for a single bit.
        if shift == 63 && byte > 1 {
            return None;
        }
        n |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(n);
        }
    }
    None
}

/// Reads one message from the host, taking a short cut for `Output`.
pub fn read_host(r: &mut impl Read) -> io::Result<Option<HostMsg>> {
    let Some(mut body) = read_body(r)? else {
        return Ok(None);
    };
    if body.first() == Some(&OUTPUT) {
        let mut at = 1;
        let mut next = || take_varint(&body, &mut at);
        let (id, seq, len) = (next(), next(), next());
        if let (Some(id), Some(seq), Some(len)) = (id, seq, len)
            && len == (body.len() - at) as u64
        {
            body.drain(..at);
            return Ok(Some(HostMsg::Output {
                id,
                seq,
                data: body,
            }));
        }
    }
    decode(&body).map(Some)
}

/// Reads one message. Returns `None` when the stream ends between frames.
pub fn read<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<Option<T>> {
    read_body(r)?.map(|body| decode(&body)).transpose()
}

fn read_body(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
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
    const STEP: usize = 1024 * 1024;
    let mut body = Vec::new();
    while body.len() < len {
        let start = body.len();
        body.resize(len.min(start + STEP), 0);
        r.read_exact(&mut body[start..])?;
    }
    Ok(Some(body))
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> io::Result<T> {
    match postcard::take_from_bytes(body) {
        Ok((msg, [])) => Ok(msg),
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
    fn the_output_short_cut_matches_the_general_encoding() {
        for (id, seq) in [(0, 0), (1, 127), (128, 16_384), (u64::MAX, u64::MAX)] {
            for len in [0, 1, 127, 128, 70_000] {
                let data: Vec<u8> = (0..=255).cycle().take(len).collect();
                let msg = HostMsg::Output {
                    id,
                    seq,
                    data: data.clone(),
                };
                let bytes = encode(&msg).unwrap();
                assert_eq!(encode_output(id, seq, &data).unwrap(), bytes);
                assert_eq!(read_host(&mut &bytes[..]).unwrap(), Some(msg));
                // A damaged frame is an error either way.
                let mut bad = bytes.clone();
                bad.push(0);
                bad[..4].copy_from_slice(&((bytes.len() - 3) as u32).to_le_bytes());
                assert!(read_host(&mut &bad[..]).is_err());
            }
        }
        let other = HostMsg::Layout {
            json: Some("x".into()),
        };
        let bytes = encode(&other).unwrap();
        assert_eq!(read_host(&mut &bytes[..]).unwrap(), Some(other));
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
