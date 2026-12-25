//! Splits the PTY stream so that OSC strings can be handled at the exact point where they
//! occur, however the stream is chunked.
//!
//! Only complete sequences and characters are passed on, so between calls the VT parser is
//! always in its ground state and everything unfinished is held here. That is what lets a
//! snapshot be taken in the middle of a sequence.

use std::str;

/// Longest OSC string kept; longer ones are dropped. Large enough for OSC 52.
const MAX_OSC: usize = 8 << 20;
/// Longest escape or control sequence passed on; longer ones are dropped.
const MAX_SEQUENCE: usize = 4096;

const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Ground,
    /// Inside a UTF-8 character.
    Utf8,
    Esc,
    EscIntermediate,
    EscSkip,
    Csi,
    CsiSkip,
    Osc,
    OscSkip,
    /// DCS, SOS, PM or APC. None of these has any effect, so the contents are dropped.
    Text,
}

pub trait Sink {
    fn feed(&mut self, bytes: &[u8]);
    /// Handles an OSC string without its introducer and terminator. A returned state replaces
    /// the scanner's own.
    fn osc(&mut self, body: &[u8], bell: bool) -> Option<State>;
}

#[derive(Default)]
pub struct Scanner {
    state: State,
    /// Unfinished sequence or character from earlier calls.
    pending: Vec<u8>,
    osc: Vec<u8>,
    /// Between `CSI ? 2026 h` and `CSI ? 2026 l`.
    pub synchronized: bool,
}

impl Scanner {
    pub fn advance(&mut self, bytes: &[u8], sink: &mut impl Sink) {
        let len = bytes.len();
        // Bytes before `start` are dealt with. `seq` is where the current sequence begins, or 0
        // when it began in an earlier call.
        let (mut start, mut seq, mut i) = (0, 0, 0);

        while i < len {
            let byte = bytes[i];
            match self.state {
                State::Ground => match memchr::memchr(ESC, &bytes[i..]) {
                    Some(n) => {
                        seq = i + n;
                        i = seq + 1;
                        self.state = State::Esc;
                    }
                    None => i = len,
                },
                State::Utf8 => {
                    self.pending.push(byte);
                    match str::from_utf8(&self.pending) {
                        Err(err) if err.error_len().is_none() => {
                            i += 1;
                            start = i;
                            continue;
                        }
                        Ok(_) => i += 1,
                        // The byte belongs to whatever follows the broken character.
                        Err(_) => _ = self.pending.pop(),
                    }
                    sink.feed(&self.pending);
                    self.pending.clear();
                    self.state = State::Ground;
                    start = i;
                }
                State::Esc | State::EscIntermediate | State::Csi => {
                    if byte == ESC {
                        // The unfinished sequence is void.
                        feed(sink, &bytes[start..seq]);
                        self.pending.clear();
                        self.state = State::Esc;
                        (start, seq) = (i, i);
                        i += 1;
                        continue;
                    }
                    let next = match (self.state, byte) {
                        (_, CAN | SUB) => State::Ground,
                        (State::Esc, b'[') => State::Csi,
                        (State::Esc, b']') => State::Osc,
                        (State::Esc, b'P' | b'X' | b'^' | b'_') => State::Text,
                        (State::Csi, 0x40..=0x7e) => State::Ground,
                        (State::Csi, _) => State::Csi,
                        (_, 0x20..=0x2f) => State::EscIntermediate,
                        (_, 0x30..=0x7e) => State::Ground,
                        (state, _) => state,
                    };
                    self.state = next;
                    i += 1;
                    match next {
                        State::Ground => self.finish_sequence(bytes, &mut start, seq, i, sink),
                        State::Osc | State::Text => {
                            feed(sink, &bytes[start..seq]);
                            self.pending.clear();
                            self.osc.clear();
                            start = i;
                        }
                        _ => {}
                    }
                }
                State::EscSkip | State::CsiSkip => {
                    let first_final = if self.state == State::CsiSkip {
                        0x40
                    } else {
                        0x30
                    };
                    if byte == ESC {
                        self.state = State::Esc;
                        seq = i;
                        start = i;
                    } else {
                        if byte == CAN || byte == SUB || (first_final..=0x7e).contains(&byte) {
                            self.state = State::Ground;
                        }
                        start = i + 1;
                    }
                    i += 1;
                }
                State::Osc | State::OscSkip | State::Text => {
                    let bell_ends = self.state != State::Text;
                    let end = bytes[i..]
                        .iter()
                        .position(|&b| matches!(b, ESC | CAN | SUB) || (b == BEL && bell_ends))
                        .map_or(len, |n| i + n);
                    if self.state == State::Osc {
                        self.osc
                            .extend(bytes[i..end].iter().filter(|&&b| b >= 0x20));
                        if self.osc.len() > MAX_OSC {
                            self.osc = Vec::new();
                            self.state = State::OscSkip;
                        }
                    }
                    if end == len {
                        (start, i) = (len, len);
                        continue;
                    }
                    let complete = self.state == State::Osc && matches!(bytes[end], BEL | ESC);
                    i = end + 1;
                    if bytes[end] == ESC {
                        self.state = State::Esc;
                        (start, seq) = (end, end);
                    } else {
                        self.state = State::Ground;
                        start = i;
                    }
                    if complete {
                        if let Some(state) = sink.osc(&self.osc, bytes[end] == BEL) {
                            self.state = state;
                        }
                        self.osc.clear();
                        self.osc.shrink_to(64 << 10);
                    }
                }
            }
        }

        match self.state {
            State::Ground => {
                let rest = &bytes[start..];
                let split = rest.len() - incomplete_utf8(rest);
                feed(sink, &rest[..split]);
                if split < rest.len() {
                    self.pending.extend_from_slice(&rest[split..]);
                    self.state = State::Utf8;
                }
            }
            State::Esc | State::EscIntermediate | State::Csi => {
                feed(sink, &bytes[start..seq]);
                self.pending.extend_from_slice(&bytes[seq..]);
                if self.pending.len() > MAX_SEQUENCE {
                    self.pending.clear();
                    let csi = self.state == State::Csi;
                    self.state = if csi { State::CsiSkip } else { State::EscSkip };
                }
            }
            _ => {}
        }
    }

    /// Ends the sequence that runs from `pending` through `bytes[seq..end]`.
    fn finish_sequence(
        &mut self,
        bytes: &[u8],
        start: &mut usize,
        seq: usize,
        end: usize,
        sink: &mut impl Sink,
    ) {
        if self.pending.len() + end - seq > MAX_SEQUENCE {
            feed(sink, &bytes[*start..seq]);
            self.pending.clear();
            *start = end;
            return;
        }
        let whole = if self.pending.is_empty() {
            &bytes[seq..end]
        } else {
            self.pending.extend_from_slice(&bytes[seq..end]);
            &self.pending
        };
        match whole {
            b"\x1b[?2026h" => self.synchronized = true,
            b"\x1b[?2026l" | b"\x1bc" => self.synchronized = false,
            _ => {}
        }
        // A sequence within one chunk is passed on together with the text around it.
        if !self.pending.is_empty() {
            sink.feed(&self.pending);
            self.pending.clear();
            *start = end;
        }
    }

    /// Code for a state that [`Self::unfinished`] bytes cannot reproduce.
    pub fn skip_code(&self) -> u8 {
        match self.state {
            State::EscSkip => 1,
            State::CsiSkip => 2,
            State::OscSkip => 3,
            State::Text => 4,
            _ => 0,
        }
    }

    pub fn state_from_code(code: u64) -> Option<State> {
        match code {
            1 => Some(State::EscSkip),
            2 => Some(State::CsiSkip),
            3 => Some(State::OscSkip),
            4 => Some(State::Text),
            _ => None,
        }
    }

    /// Appends the bytes received so far of an unfinished sequence.
    pub fn unfinished(&self, out: &mut Vec<u8>) {
        if self.state == State::Osc {
            out.extend_from_slice(b"\x1b]");
            out.extend_from_slice(&self.osc);
        } else {
            out.extend_from_slice(&self.pending);
        }
    }
}

fn feed(sink: &mut impl Sink, bytes: &[u8]) {
    if !bytes.is_empty() {
        sink.feed(bytes);
    }
}

/// Length of the unfinished character at the end of `bytes`.
fn incomplete_utf8(bytes: &[u8]) -> usize {
    for n in 1..=bytes.len().min(3) {
        let tail = &bytes[bytes.len() - n..];
        if tail[0] >= 0xc0 {
            let unfinished = str::from_utf8(tail).is_err_and(|err| err.error_len().is_none());
            return if unfinished { n } else { 0 };
        }
        if tail[0] < 0x80 {
            return 0;
        }
    }
    0
}
