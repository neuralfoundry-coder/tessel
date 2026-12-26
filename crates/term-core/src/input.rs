//! Direct handling of the bulk of terminal output: text, line ends and SGR. Everything else
//! goes through the general VT parser, whose behavior this must match exactly.

use std::str;

use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::{Attr, CharsetIndex, Color, Handler, NamedColor, Rgb};

use crate::terminal::{Queue, Terminal};

pub const ESC: u8 = 0x1b;

/// Most parameters the parser accepts in a control sequence.
const MAX_PARAMS: usize = 32;

impl Terminal {
    /// Prints text and executes control characters.
    pub(crate) fn print(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while let Some(&byte) = bytes.get(i) {
            i += 1;
            match byte {
                0x20..=0x7e => {
                    let end = i + ascii_len(&bytes[i..]);
                    self.term.input_ascii(&bytes[i - 1..end]);
                    self.last_char = Some(bytes[end - 1].into());
                    i = end;
                }
                b'\n' | 0x0b | 0x0c => self.term.linefeed(),
                b'\r' => self.term.carriage_return(),
                b'\t' => self.term.put_tab(1),
                0x08 => self.term.backspace(),
                0x07 => self.term.bell(),
                0x0e => self.term.set_active_charset(CharsetIndex::G1),
                0x0f => self.term.set_active_charset(CharsetIndex::G0),
                0x00..=0x1f => {}
                0x7f => self.last_char = Some('\x7f'),
                0x80.. => {
                    let rest = &bytes[i..];
                    let end = i + rest.iter().position(u8::is_ascii).unwrap_or(rest.len());
                    self.print_unicode(&bytes[i - 1..end]);
                    i = end;
                }
            }
        }
    }

    /// Prints a run of bytes outside ASCII.
    fn print_unicode(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let (valid, broken) = match str::from_utf8(bytes) {
                Ok(text) => (text, 0),
                Err(err) => {
                    let (valid, rest) = bytes.split_at(err.valid_up_to());
                    let broken = err.error_len().unwrap_or(rest.len());
                    (str::from_utf8(valid).unwrap_or_default(), broken)
                }
            };
            for c in valid.chars() {
                match c {
                    // C1 controls have no effect.
                    '\u{80}'..='\u{9f}' => continue,
                    '가'..='힣' | '一'..='\u{9fff}' | 'ぁ'..='ゖ' | 'ァ'..='ヺ' => {
                        self.term.input_wide(c);
                    }
                    _ => self.term.input(c),
                }
                self.last_char = Some(c);
            }
            let rest = &bytes[valid.len()..];
            if broken > 1 || (broken == 1 && rest[0] > 0x9f) {
                self.term.input(char::REPLACEMENT_CHARACTER);
                self.last_char = Some(char::REPLACEMENT_CHARACTER);
            }
            bytes = &rest[broken..];
        }
    }

    /// `REP`. The parser does not see printed characters, so it cannot do this.
    pub(crate) fn repeat(&mut self, params: &[u8]) {
        let mut separators = 0;
        let mut first: u16 = 0;
        for &byte in params {
            match byte {
                b'0'..=b'9' if separators == 0 => first = append_digit(first, byte),
                b'0'..=b'9' => {}
                b';' | b':' => separators += 1,
                // Ignored inside a sequence, or already executed.
                0x00..=0x1f | 0x7f.. => {}
                _ => return,
            }
        }
        if let Some(c) = self.last_char.filter(|_| separators < MAX_PARAMS) {
            for _ in 0..first.max(1) {
                self.term.input(c);
            }
        }
    }
}

/// Number of printable ASCII characters that `bytes` starts with.
#[inline]
fn ascii_len(bytes: &[u8]) -> usize {
    let printable = |byte: u8| byte.wrapping_sub(0x20) < 0x5f;
    let (blocks, _) = bytes.as_chunks::<16>();
    let full = blocks
        .iter()
        .take_while(|block| block.iter().fold(true, |all, &byte| all & printable(byte)))
        .count()
        * 16;
    let rest = &bytes[full..];
    full + rest
        .iter()
        .position(|&byte| !printable(byte))
        .unwrap_or(rest.len())
}

fn append_digit(value: u16, digit: u8) -> u16 {
    value
        .saturating_mul(10)
        .saturating_add((digit - b'0').into())
}

/// Applies the parameters of an SGR sequence. Returns false, without any effect, if they need
/// the general parser.
pub fn set_attributes(term: &mut Term<Queue>, text: &[u8]) -> bool {
    let mut params = [0u16; MAX_PARAMS];
    let mut last = 0;
    for &byte in text {
        match byte {
            b'0'..=b'9' => params[last] = append_digit(params[last], byte),
            b';' if last + 1 < MAX_PARAMS => last += 1,
            _ => return false,
        }
    }

    let mut params = params[..=last].iter().copied();
    while let Some(param) = params.next() {
        let attr = match param {
            0 => Attr::Reset,
            1 => Attr::Bold,
            2 => Attr::Dim,
            3 => Attr::Italic,
            4 => Attr::Underline,
            7 => Attr::Reverse,
            8 => Attr::Hidden,
            9 => Attr::Strike,
            22 => Attr::CancelBoldDim,
            23 => Attr::CancelItalic,
            24 => Attr::CancelUnderline,
            27 => Attr::CancelReverse,
            28 => Attr::CancelHidden,
            29 => Attr::CancelStrike,
            30..=37 => Attr::Foreground(Color::Named(ANSI[usize::from(param - 30)])),
            39 => Attr::Foreground(Color::Named(NamedColor::Foreground)),
            40..=47 => Attr::Background(Color::Named(ANSI[usize::from(param - 40)])),
            49 => Attr::Background(Color::Named(NamedColor::Background)),
            90..=97 => Attr::Foreground(Color::Named(ANSI[usize::from(param - 90 + 8)])),
            100..=107 => Attr::Background(Color::Named(ANSI[usize::from(param - 100 + 8)])),
            59 => Attr::UnderlineColor(None),
            38 | 48 | 58 => {
                let Some(color) = extended_color(&mut params) else {
                    continue;
                };
                match param {
                    38 => Attr::Foreground(color),
                    48 => Attr::Background(color),
                    _ => Attr::UnderlineColor(Some(color)),
                }
            }
            _ => continue,
        };
        term.terminal_attribute(attr);
    }
    true
}

/// On an invalid color, the parameters read so far stay consumed.
fn extended_color(params: &mut impl Iterator<Item = u16>) -> Option<Color> {
    let mut byte = || u8::try_from(params.next()?).ok();
    match byte()? {
        2 => Some(Color::Spec(Rgb {
            r: byte()?,
            g: byte()?,
            b: byte()?,
        })),
        5 => Some(Color::Indexed(byte()?)),
        _ => None,
    }
}

const ANSI: [NamedColor; 16] = [
    NamedColor::Black,
    NamedColor::Red,
    NamedColor::Green,
    NamedColor::Yellow,
    NamedColor::Blue,
    NamedColor::Magenta,
    NamedColor::Cyan,
    NamedColor::White,
    NamedColor::BrightBlack,
    NamedColor::BrightRed,
    NamedColor::BrightGreen,
    NamedColor::BrightYellow,
    NamedColor::BrightBlue,
    NamedColor::BrightMagenta,
    NamedColor::BrightCyan,
    NamedColor::BrightWhite,
];

#[cfg(test)]
mod tests {
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::{Config, TermMode};
    use alacritty_terminal::vte::ansi::Processor;
    use unicode_width::UnicodeWidthChar;

    use super::*;
    use crate::terminal::NoSync;
    use crate::{Size, Terminal};

    /// The plain VT parser and [`Handler::input`], without any of the shortcuts taken here.
    struct Reference {
        term: Term<Queue>,
        parser: Processor<NoSync>,
    }

    impl Reference {
        fn new(terminal: &Terminal, scrollback: usize) -> Self {
            let config = Config {
                scrolling_history: scrollback,
                kitty_keyboard: true,
                ..Config::default()
            };
            let term = Term::new(config, terminal.term.grid(), Queue::default());
            Self {
                term,
                parser: Processor::new(),
            }
        }

        fn assert_matches(&self, terminal: &Terminal, context: &str) {
            let (expected, actual) = (&self.term, &terminal.term);
            assert_eq!(expected.mode(), actual.mode(), "{context}");
            assert_eq!(
                expected.active_charset(),
                actual.active_charset(),
                "{context}"
            );
            assert_eq!(
                expected.scroll_region(),
                actual.scroll_region(),
                "{context}"
            );
            for alt in [false, true] {
                let grid = |term: &Term<Queue>| {
                    if alt {
                        term.grid()
                    } else {
                        term.primary_grid()
                    }
                    .clone()
                };
                let (expected, actual) = (grid(expected), grid(actual));
                assert_eq!(expected.cursor, actual.cursor, "{context}");
                assert_eq!(expected.saved_cursor, actual.saved_cursor, "{context}");
                assert_eq!(expected.total_lines(), actual.total_lines(), "{context}");
                for line in expected.topmost_line().0..=expected.bottommost_line().0 {
                    for col in 0..expected.columns() {
                        let at = (Line(line), Column(col));
                        assert_eq!(
                            expected[at.0][at.1], actual[at.0][at.1],
                            "{context}, line {line}, column {col}"
                        );
                    }
                }
            }
        }
    }

    /// xorshift
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as usize % n
        }

        fn pick<'a>(&mut self, items: &[&'a [u8]]) -> &'a [u8] {
            items[self.below(items.len())]
        }
    }

    const TEXT: &[&[u8]] = &[
        b"a",
        b"plain words ",
        b"0123456789abcdefghijklmnopqrstuvwxyz~!@#$%^&*()_+ 0123456789",
        "한".as_bytes(),
        "한글과 漢字 カナ ひらがな".as_bytes(),
        "가나다라마바사아자차카타파하".as_bytes(),
        "e\u{301}\u{302}".as_bytes(),
        "\u{301}".as_bytes(),
        "한\u{301}".as_bytes(),
        "👍🏽 é ─ \u{ad}\u{200b}\u{200d}".as_bytes(),
        "\u{85}x\u{9b}31m".as_bytes(),
        b"\x7f",
        b"\xff\xfe",
        b"\x80\x9b",
        b"\xed\x95",
        b"\xf0\x9f\x91",
        b"\xc3(",
        b"\xe0\x80\x80",
    ];
    const CONTROLS: &[&[u8]] = &[
        b"\r\n",
        b"\r\n",
        b"\r\n",
        b"\r",
        b"\n",
        b"\x0b",
        b"\x0c",
        b"\t",
        b"\x08",
        b"\x07",
        b"\x0e",
        b"\x0f",
        b"\x00\x05",
        b"\x1a",
    ];
    const SGR: &[&[u8]] = &[
        b"\x1b[m",
        b"\x1b[0m",
        b"\x1b[;1m",
        b"\x1b[31m",
        b"\x1b[1;97;104m",
        b"\x1b[2;3;4;5;6;7;8;9m",
        b"\x1b[21;22;23;24;25;27;28;29m",
        b"\x1b[39;49;59m",
        b"\x1b[38;5;200;48;5;17m",
        b"\x1b[38;2;1;2;3;48;2;4;5;6;58;2;7;8;9;1m",
        b"\x1b[38;5;256;1m",
        b"\x1b[38;2;1;999;3;4m",
        b"\x1b[38;9;1m",
        b"\x1b[38;258;5;1m",
        b"\x1b[48;5m",
        b"\x1b[38m",
        b"\x1b[4:3;58:2::9:8:7m",
        b"\x1b[38:5:9m",
        b"\x1b[99999999;1m",
        b"\x1b[1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;3m",
        b"\x1b[1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;3m",
        b"\x1b[?1m",
        b"\x1b[>4;1m",
        b"\x1b[3\r1m",
        b"\x1b[1 m",
        b"\x1b]8;id=a;http://x/\x07",
        b"\x1b]8;;\x1b\\",
    ];
    const OTHER: &[&[u8]] = &[
        b"\x1b[b",
        b"\x1b[3b",
        b"\x1b[40;2b",
        b"\x1b[2:9b",
        b"\x1b[2;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;b",
        b"\x1b[2;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;b",
        b"\x1b[?3b",
        b"\x1b[2\r2b",
        b"\x1b[3 b",
        b"\x1b[3?b",
        b"\x1b[4h",
        b"\x1b[4l",
        b"\x1b[?7l",
        b"\x1b[?7h",
        b"\x1b[?7h",
        b"\x1b(0",
        b"\x1b(B",
        b"\x1b)0",
        b"\x1b[2;4r",
        b"\x1b[r",
        b"\x1b[?6h",
        b"\x1b[?6l",
        b"\x1b[H",
        b"\x1b[2;3H",
        b"\x1b[4;12H",
        b"\x1b[A",
        b"\x1b[5C",
        b"\x1b[3D",
        b"\x1b[J",
        b"\x1b[1J",
        b"\x1b[2J",
        b"\x1b[3J",
        b"\x1b[K",
        b"\x1b[1K",
        b"\x1b[3P",
        b"\x1b[2@",
        b"\x1b[3X",
        b"\x1b[2L",
        b"\x1b[M",
        b"\x1b[2S",
        b"\x1b[T",
        b"\x1bM",
        b"\x1bE",
        b"\x1b7",
        b"\x1b8",
        b"\x1b#8",
        b"\x1b[?1049h",
        b"\x1b[?1049l",
        b"\x1bH",
        b"\x1b[g",
        b"\x1b[3\x1b[1m",
        b"\x1b[3\x18",
        b"\x1bP1$r0m\x1b\\",
        b"\x1b_x\x1b\\",
        b"\x1b[?2026h",
        b"\x1b[?2026l",
        b"\x1b[>1u",
        b"\x1b[>31u",
        b"\x1b[=1u",
        b"\x1b[=1;3u",
        b"\x1b[<u",
        b"\x1b[<9u",
        b"\x1b]133;A\x07",
        b"\x1b]2;t\x07",
        b"\x1bc",
    ];

    /// Random output in random chunks must leave the same state as the plain parser.
    #[test]
    fn matches_the_plain_parser() {
        let rounds = std::env::var("FUZZ_ROUNDS").map_or(400, |rounds| rounds.parse().unwrap());
        for seed in 1..=rounds {
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed));
            let size = |rng: &mut Rng| Size {
                cols: 2 + rng.below(40) as u16,
                rows: 1 + rng.below(7) as u16,
            };
            let scrollback = [0, 2, 30][rng.below(3)];
            let mut terminal = Terminal::new(size(&mut rng), scrollback);
            let mut reference = Reference::new(&terminal, scrollback);
            for _ in 0..6 {
                let mut input = Vec::new();
                for _ in 0..rng.below(40) {
                    let kind = [TEXT, TEXT, CONTROLS, SGR, OTHER][rng.below(5)];
                    input.extend_from_slice(rng.pick(kind));
                }
                reference.parser.advance(&mut reference.term, &input);
                let mut rest = &input[..];
                while !rest.is_empty() {
                    let (chunk, tail) = rest.split_at(1 + rng.below(rest.len()));
                    terminal.advance(chunk);
                    rest = tail;
                }
                // Both parsers hold back an unfinished character, but show it only here.
                for bytes in [&b"."[..], b"\x1b[m"] {
                    reference.parser.advance(&mut reference.term, bytes);
                    terminal.advance(bytes);
                }
                let text = String::from_utf8_lossy(&input);
                reference.assert_matches(&terminal, &format!("seed {seed}, {text:?}"));
                if rng.below(3) == 0 {
                    terminal.resize(size(&mut rng));
                    // `Term::resize` takes any `Dimensions`; the other grid has the new ones.
                    reference.term.resize(terminal.term.grid().clone());
                }
            }
        }
    }

    #[test]
    fn unusual_modes_are_reached() {
        let mut terminal = Terminal::new(Size { cols: 8, rows: 2 }, 0);
        terminal.advance(b"abcdef\r\x1b[4h\x1b(0qq\x1b(Bz");
        assert!(terminal.term.mode().contains(TermMode::INSERT));
        let row: String = terminal.term.grid()[Line(0)][..]
            .iter()
            .map(|cell| cell.c)
            .collect();
        assert_eq!(row, "──zabcde");
    }

    #[test]
    fn wide_ranges_are_wide() {
        for range in ['가'..='힣', '一'..='\u{9fff}', 'ぁ'..='ゖ', 'ァ'..='ヺ'] {
            assert!(range.into_iter().all(|c| c.width() == Some(2)));
        }
    }

    #[test]
    fn ascii_runs() {
        let mut text = [b'x'; 40];
        assert_eq!(ascii_len(&text), 40);
        for i in 0..40 {
            for byte in [0x00, 0x0a, 0x1f, 0x7f, 0x80, 0xff] {
                text[i] = byte;
                assert_eq!(ascii_len(&text), i);
            }
            text[i] = if i % 2 == 0 { b' ' } else { b'~' };
        }
    }
}
