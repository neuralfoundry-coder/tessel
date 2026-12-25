//! Splits the PTY stream into text and sequences, however it is chunked.
//!
//! Only complete sequences and characters are passed on, and everything unfinished is held
//! here. That is what lets marks be placed at the exact point where they occur, and a snapshot
//! be taken in the middle of a sequence.
use std::{mem, str};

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
    /// Handles text and control characters. Never contains `ESC`; an unfinished character at
    /// the end is a broken one.
    fn text(&mut self, bytes: &[u8]);
    /// Handles one complete escape or control sequence other than a string.
    fn sequence(&mut self, bytes: &[u8]);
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
        // Where the current sequence begins, or 0 when it began in an earlier call.
        let mut seq = 0;
        let mut i = 0;

        while i < len {
            let byte = bytes[i];
            match self.state {
                State::Ground => {
                    let end = memchr::memchr(ESC, &bytes[i..]).map_or(len, |n| i + n);
                    let mut text = &bytes[i..end];
                    if end == len {
                        let (complete, rest) = text.split_at(text.len() - incomplete_utf8(text));
                        if !rest.is_empty() {
                            self.pending.extend_from_slice(rest);
                            self.state = State::Utf8;
                        }
                        text = complete;
                    }
                    if !text.is_empty() {
                        sink.text(text);
                    }
                    if end == len {
                        break;
                    }
                    if let Some(csi_end) = plain_csi(&bytes[end..]) {
                        i = end + csi_end;
                        self.dispatch(&bytes[end..i], sink);
                    } else {
                        self.state = State::Esc;
                        seq = end;
                        i = end + 1;
                    }
                }
                State::Utf8 => {
                    self.pending.push(byte);
                    match str::from_utf8(&self.pending) {
                        Err(err) if err.error_len().is_none() => {
                            i += 1;
                            continue;
                        }
                        Ok(_) => i += 1,
                        // The byte belongs to whatever follows the broken character.
                        Err(_) => _ = self.pending.pop(),
                    }
                    sink.text(&self.pending);
                    self.pending.clear();
                    self.state = State::Ground;
                }
                State::Esc | State::EscIntermediate | State::Csi => {
                    i += 1;
                    self.state = match (self.state, byte) {
                        (_, ESC) => {
                            // The unfinished sequence is void.
                            self.pending.clear();
                            seq = i - 1;
                            State::Esc
                        }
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
                    match self.state {
                        State::Ground if self.pending.is_empty() => {
                            self.dispatch(&bytes[seq..i], sink);
                        }
                        State::Ground => {
                            let mut whole = mem::take(&mut self.pending);
                            whole.extend_from_slice(&bytes[seq..i]);
                            self.dispatch(&whole, sink);
                            whole.clear();
                            self.pending = whole;
                        }
                        State::Osc | State::Text => {
                            self.pending.clear();
                            self.osc.clear();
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
                    } else if byte == CAN || byte == SUB || (first_final..=0x7e).contains(&byte) {
                        self.state = State::Ground;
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
                        break;
                    }
                    let complete = self.state == State::Osc && matches!(bytes[end], BEL | ESC);
                    i = end + 1;
                    if bytes[end] == ESC {
                        self.state = State::Esc;
                        seq = end;
                    } else {
                        self.state = State::Ground;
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

        if matches!(self.state, State::Esc | State::EscIntermediate | State::Csi) {
            self.pending.extend_from_slice(&bytes[seq..]);
            if self.pending.len() > MAX_SEQUENCE {
                self.pending.clear();
                let csi = self.state == State::Csi;
                self.state = if csi { State::CsiSkip } else { State::EscSkip };
            }
        }
    }

    fn dispatch(&mut self, sequence: &[u8], sink: &mut impl Sink) {
        if sequence.len() > MAX_SEQUENCE {
            return;
        }
        match sequence {
            b"\x1b[?2026h" => self.synchronized = true,
            b"\x1b[?2026l" | b"\x1bc" => self.synchronized = false,
            _ => {}
        }
        sink.sequence(sequence);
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

/// Length of the control sequence that `bytes` starts with, if it is complete and contains
/// nothing out of the ordinary.
#[inline]
fn plain_csi(bytes: &[u8]) -> Option<usize> {
    if bytes.get(1) != Some(&b'[') {
        return None;
    }
    let last = 2 + bytes[2..]
        .iter()
        .position(|byte| !(0x20..=0x3f).contains(byte))?;
    (0x40..=0x7e).contains(&bytes[last]).then_some(last + 1)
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
