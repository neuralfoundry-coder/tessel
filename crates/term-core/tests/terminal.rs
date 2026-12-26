use term_core::{
    Block, BlockStatus, Color, CursorShape, Event, Frame, Scroll, SelectionKind, Size, Terminal,
    ViewPoint, flags,
};

fn term(cols: u16, rows: u16) -> Terminal {
    Terminal::new(Size { cols, rows }, 1000)
}

fn fed(cols: u16, rows: u16, input: &str) -> Terminal {
    let mut t = term(cols, rows);
    t.advance(input.as_bytes());
    t
}

fn at(col: u16, row: u16) -> ViewPoint {
    ViewPoint { col, row }
}

fn rows(frame: &Frame) -> Vec<String> {
    frame
        .cells
        .chunks(frame.size.cols.into())
        .map(|row| {
            let mut text = String::new();
            for cell in row
                .iter()
                .filter(|cell| cell.flags & flags::WIDE_SPACER == 0)
            {
                text.push(cell.ch);
                text.push_str(cell.combining.as_deref().unwrap_or(""));
            }
            text.trim_end().to_owned()
        })
        .collect()
}

/// Viewport rows that carry a mark, with the text shown there.
fn marked(t: &Terminal) -> Vec<(u64, String)> {
    let frame = t.frame();
    let rows = rows(&frame);
    let marks = frame.marks.iter().zip(rows);
    marks
        .filter_map(|(mark, row)| mark.map(|mark| (mark.block, row)))
        .collect()
}

fn flagged(frame: &Frame, flag: u16) -> Vec<(usize, usize)> {
    let cols = usize::from(frame.size.cols);
    let cells = frame.cells.iter().enumerate();
    cells
        .filter(|(_, c)| c.flags & flag != 0)
        .map(|(i, _)| (i % cols, i / cols))
        .collect()
}

/// What PowerShell sends for one command with VS Code style integration.
fn command(name: &str, output: &str, code: i32) -> String {
    format!(
        "\x1b]133;A\x07\x1b]9;9;\"C:\\work\"\x07PS C:\\work> \x1b]133;B\x07{name}\
         \x1b]633;E;{name}\x07\r\n\x1b]133;C\x07{output}\x1b]133;D;{code}\x07"
    )
}

const PROMPT: &str = "\x1b]133;A\x1b\\PS C:\\work> \x1b]133;B\x1b\\";

fn without_times(t: &Terminal) -> Vec<Block> {
    let mut blocks = t.blocks();
    for block in &mut blocks {
        block.started_unix_ms = block.started_unix_ms.map(|_| 0);
        block.duration_ms = block.duration_ms.map(|_| 0);
    }
    blocks
}

/// Frames at every scroll position.
fn all_frames(t: &mut Terminal) -> Vec<Frame> {
    t.scroll(Scroll::Bottom);
    let mut frames = vec![t.frame()];
    while frames.last().unwrap().display_offset < frames[0].history_len {
        t.scroll(Scroll::PageUp);
        frames.push(t.frame());
    }
    t.scroll(Scroll::Bottom);
    frames
}

/// Compares frames, reporting only the first difference.
fn assert_same(left: &mut Terminal, right: &mut Terminal, context: &str) {
    let (left, right) = (all_frames(left), all_frames(right));
    for (a, b) in left.iter().zip(&right) {
        assert_eq!(rows(a), rows(b), "{context}");
        assert_eq!(a.marks, b.marks, "{context}");
        assert_eq!(a.cursor, b.cursor, "{context}");
        for (i, (a, b)) in a.cells.iter().zip(&b.cells).enumerate() {
            assert_eq!(a, b, "{context}, cell {i}");
        }
    }
    assert!(left == right, "{context}");
}

fn assert_restores(t: &mut Terminal, scrollback: usize) -> Terminal {
    t.scroll(Scroll::Bottom);
    let snapshot = t.snapshot();
    let mut copy = Terminal::new(t.size(), scrollback);
    copy.advance(&snapshot);
    assert_same(t, &mut copy, "restored");
    assert_eq!(t.modes(), copy.modes());
    assert_eq!(t.blocks(), copy.blocks());
    for block in t.blocks() {
        assert_eq!(t.block_output(block.id), copy.block_output(block.id));
    }
    let again = copy.snapshot();
    assert_eq!(
        String::from_utf8_lossy(&snapshot),
        String::from_utf8_lossy(&again)
    );
    copy
}

#[test]
fn is_send() {
    fn check<T: Send>() {}
    check::<Terminal>();
}

#[test]
fn powershell_like_session() {
    let mut t = term(40, 10);
    let events = t.advance(command("ls", "a.txt\r\nb.txt\r\n", 0).as_bytes());
    assert_eq!(
        events,
        [Event::Cwd("C:\\work".into()), Event::BlocksChanged]
    );
    t.advance(command("bad", "no such command\r\n", 1).as_bytes());
    t.advance(PROMPT.as_bytes());

    let blocks = t.blocks();
    assert_eq!(blocks.iter().map(|b| b.id).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(blocks[0].command.as_deref(), Some("ls"));
    assert_eq!(blocks[0].cwd.as_deref(), Some("C:\\work"));
    assert_eq!(blocks[0].status, BlockStatus::Finished(Some(0)));
    assert!(blocks[0].started_unix_ms.is_some() && blocks[0].duration_ms.is_some());
    assert_eq!(blocks[1].status, BlockStatus::Finished(Some(1)));
    assert_eq!(blocks[2].status, BlockStatus::Prompt);
    assert_eq!(blocks[2].started_unix_ms, None);

    assert_eq!(t.block_output(1).as_deref(), Some("a.txt\nb.txt"));
    assert_eq!(t.block_output(2).as_deref(), Some("no such command"));
    assert_eq!(t.block_output(3), None);
    let at: Vec<_> = (0..7).map(|row| t.block_at(row)).collect();
    assert_eq!(
        at,
        [Some(1), Some(1), Some(1), Some(2), Some(2), Some(3), None]
    );
}

#[test]
fn running_block_and_ntstatus() {
    let mut t = term(40, 5);
    t.advance(format!("{PROMPT}ping\r\n\x1b]133;C\x07one\r\ntw").as_bytes());
    assert_eq!(t.blocks()[0].status, BlockStatus::Running);
    assert_eq!(t.blocks()[0].command.as_deref(), Some("ping"));
    assert_eq!(t.block_output(1).as_deref(), Some("one\ntw"));
    t.advance(b"o\x1b]133;D;3221225786\x07");
    assert_eq!(
        t.blocks()[0].status,
        BlockStatus::Finished(Some(-1073741510))
    );
    assert_eq!(t.block_output(1).as_deref(), Some("one\ntwo"));
}

#[test]
fn output_without_final_newline() {
    let t = fed(40, 5, &(command("echo", "abc", 0) + PROMPT));
    assert_eq!(t.block_output(1).as_deref(), Some("abc"));
    assert_eq!(rows(&t.frame())[1], "abcPS C:\\work>");
    assert_eq!(t.frame().marks[1].unwrap().block, 2);
}

#[test]
fn missing_and_repeated_marks() {
    // Empty prompts and redrawn prompts leave no block behind.
    let mut t = fed(
        40,
        8,
        &format!("{PROMPT}\r\n\x1b]133;D\x07{PROMPT}\r{PROMPT}"),
    );
    assert_eq!(t.blocks().len(), 1);
    assert_eq!(marked(&t).len(), 1);
    // No end mark: the next prompt ends the block.
    t.advance(format!("x\r\n\x1b]133;C\x07out\r\n{PROMPT}").as_bytes());
    let blocks = t.blocks();
    assert_eq!(blocks[0].status, BlockStatus::Finished(None));
    assert_eq!(t.block_output(blocks[0].id).as_deref(), Some("out"));
    // A stray end mark changes nothing.
    let mut t = term(40, 5);
    assert_eq!(t.advance(b"\x1b]133;D;0\x07"), []);
    // Continuation prompts are not blocks.
    t.advance(format!("{PROMPT}\r\n\x1b]133;A;k=s\x07>> ").as_bytes());
    assert_eq!(t.blocks().len(), 1);
}

#[test]
fn command_line_escapes() {
    let mut t = term(40, 5);
    let input = "\x1b]133;A\x07\x1b]633;E;echo a\\x3b b\\\\c \\xed\\x95\\x9c한;nonce\x07";
    t.advance(input.as_bytes());
    assert_eq!(t.blocks()[0].command.as_deref(), Some("echo a; b\\c 한한"));
}

#[test]
fn cwd_from_url() {
    let mut t = term(40, 5);
    let cwd = |t: &mut Terminal, input: &str| t.advance(input.as_bytes());
    assert_eq!(
        cwd(&mut t, "\x1b]7;file://PC/C:/%ED%95%9C%20글\x07"),
        [Event::Cwd("C:\\한 글".into())]
    );
    assert_eq!(cwd(&mut t, "\x1b]7;file://PC/C:/%ED%95%9C%20글\x07"), []);
    assert_eq!(
        cwd(&mut t, "\x1b]7;file:///home/me/100%\x07"),
        [Event::Cwd("/home/me/100%".into())]
    );
    assert_eq!(
        cwd(
            &mut t,
            "\x1b]7;http://x/y\x07\x1b]9;4;1;50\x07\x1b]9;hello\x07"
        ),
        []
    );
}

#[test]
fn split_at_every_byte() {
    let input = format!(
        "{}\x1b]2;제목\x1b\\\x1b[1;38;5;200m색\u{301}\x1b[0m\x1bP1$r0m\x1b\\{}\x1b]7;file://h/C:/a\x07{PROMPT}\
         \x1b]52;c;aGk=\x07",
        command("dir", "한글 output\r\n", 0),
        command("x", "", 3),
    );
    let bytes = input.as_bytes();
    let mut whole = term(30, 8);
    let expected = whole.advance(bytes);
    assert!(expected.contains(&Event::Title("제목".into())));
    assert!(expected.contains(&Event::ClipboardStore("hi".into())));
    for split in 0..=bytes.len() {
        let mut t = term(30, 8);
        let mut events = t.advance(&bytes[..split]);
        // A copy made mid-sequence must continue seamlessly.
        let mut copy = term(30, 8);
        copy.advance(&t.snapshot());
        copy.advance(&bytes[split..]);
        events.extend(t.advance(&bytes[split..]));
        let quiet = |events: &[Event]| -> Vec<Event> {
            events
                .iter()
                .filter(|e| **e != Event::BlocksChanged)
                .cloned()
                .collect()
        };
        assert_eq!(quiet(&events), quiet(&expected), "split at {split}");
        for t in [&t, &copy] {
            assert_eq!(t.frame(), whole.frame(), "split at {split}");
            assert_eq!(without_times(t), without_times(&whole), "split at {split}");
        }
    }
    let mut t = term(30, 8);
    for byte in bytes {
        t.advance(&[*byte]);
    }
    assert_eq!(t.frame(), whole.frame());
    assert_eq!(without_times(&t), without_times(&whole));
}

#[test]
fn oversized_and_aborted_sequences() {
    let mut t = term(20, 3);
    t.advance(b"\x1b]2;");
    for _ in 0..200 {
        t.advance(&[b'x'; 64 << 10]);
    }
    assert!(t.snapshot().len() < 4096);
    let mut copy = term(20, 3);
    copy.advance(&t.snapshot());
    for t in [&mut t, &mut copy] {
        assert_eq!(t.advance(b"xx\x07ok"), []);
        assert_eq!(rows(&t.frame())[0], "ok");
    }
    // An escape inside a sequence voids it.
    let mut t = term(20, 3);
    t.advance(b"\x1b[3\x1b]133;A\x07hello");
    assert_eq!(marked(&t), [(1, "hello".into())]);
    let mut t = term(20, 3);
    t.advance(&[b"\x1b[".as_slice(), &[b'1'; 10_000]].concat());
    t.advance(b"mok");
    assert_eq!(rows(&t.frame())[0], "ok");
}

#[test]
fn clipboard_load_is_dropped() {
    let mut t = term(20, 3);
    assert_eq!(t.advance(b"\x1b]52;c;?\x07\x1b]52;p;?\x1b\\"), []);
    assert_eq!(
        t.advance(b"\x1b]52;;7ZWc\x07"),
        [Event::ClipboardStore("한".into())]
    );
}

#[test]
fn replies() {
    let mut t = term(20, 3);
    assert_eq!(
        t.advance(b"ab\x1b[6n"),
        [Event::PtyWrite(b"\x1b[1;3R".to_vec())]
    );
    let reply = Event::PtyWrite(b"\x1b]4;196;rgb:ffff/0000/0000\x07".to_vec());
    assert_eq!(t.advance(b"\x1b]4;196;?\x07"), [reply]);
    assert_eq!(t.advance(b"\x07"), [Event::Bell]);
}

#[test]
fn marks_follow_reflow() {
    let input: String = (0..6)
        .map(|n| {
            command(
                &format!("cmd{n}"),
                &format!("{n}{}\r\n", "한a".repeat(12)),
                0,
            )
        })
        .collect();
    let mut t = fed(60, 40, &(input + PROMPT));
    let outputs: Vec<_> = (1..=6).map(|id| t.block_output(id)).collect();
    let check = |t: &mut Terminal, cols: u16| {
        t.resize(Size { cols, rows: 40 });
        t.scroll(Scroll::Top);
        let mut starts = Vec::new();
        loop {
            starts.extend(marked(t));
            if t.frame().display_offset == 0 {
                break;
            }
            t.scroll(Scroll::PageDown);
        }
        starts.dedup();
        let ids: Vec<_> = starts.iter().map(|(id, _)| *id).collect();
        assert!((1..=7).all(|id| ids.contains(&id)), "{cols}: {ids:?}");
        let prompt: String = "PS C:\\work>".chars().take(cols.into()).collect();
        for (_, text) in &starts {
            assert!(text.starts_with(prompt.trim_end()), "{cols}: {text:?}");
        }
        for id in 1..=6 {
            assert_eq!(t.block_output(id), outputs[id as usize - 1], "cols {cols}");
        }
    };
    for cols in [30, 17, 13, 7, 5, 4, 3, 9, 20, 61, 200, 60, 16, 60] {
        check(&mut t, cols);
    }
}

#[test]
fn mark_inside_a_wrapped_line() {
    // The prompt starts in the middle of a line that then wraps.
    let mut t = fed(20, 6, &(command("x", "0123456789", 0) + PROMPT));
    for cols in [8, 5, 11, 40, 10, 20] {
        t.resize(Size { cols, rows: 6 });
        assert_eq!(
            t.block_output(1).as_deref(),
            Some("0123456789"),
            "cols {cols}"
        );
        assert_eq!(t.blocks().len(), 2);
    }
}

#[test]
fn marks_survive_height_changes() {
    let mut t = fed(
        30,
        10,
        &(command("a", "1\r\n2\r\n", 0) + &command("b", "3\r\n", 0) + PROMPT),
    );
    for rows in [3, 1, 20, 2, 10] {
        t.resize(Size { cols: 30, rows });
        assert_eq!(t.block_output(1).as_deref(), Some("1\n2"));
        assert_eq!(t.block_output(2).as_deref(), Some("3"));
        assert!(
            marked(&t)
                .iter()
                .all(|(_, text)| text.starts_with("PS C:\\work>"))
        );
    }
}

#[test]
fn trimming() {
    let mut t = Terminal::new(Size { cols: 30, rows: 5 }, 20);
    for n in 0..50 {
        t.advance(command(&format!("c{n}"), &format!("out{n}\r\n"), 0).as_bytes());
    }
    t.advance(PROMPT.as_bytes());
    let blocks = t.blocks();
    assert_eq!(blocks.last().unwrap().id, 51);
    assert!(blocks.len() <= 14, "{}", blocks.len());
    assert!(t.block_output(1).is_none() && !t.scroll_to_block(1) && !t.toggle_fold(1));
    for block in &blocks[1..blocks.len() - 1] {
        assert_eq!(
            t.block_output(block.id),
            Some(format!("out{}", block.id - 1))
        );
        assert!(t.scroll_to_block(block.id));
        assert!(marked(&t).iter().any(|(id, text)| {
            *id == block.id && text.ends_with(&format!("c{}", block.id - 1))
        }));
    }

    // Output longer than the scrollback: the rest still belongs to the block.
    let long: String = (0..100).map(|n| format!("line{n}\r\n")).collect();
    t.advance(format!("big\r\n\x1b]133;C\x07{long}").as_bytes());
    assert_eq!(t.blocks().len(), 1);
    assert!(t.block_output(51).unwrap().ends_with("line98\nline99"));
    t.advance(format!("\x1b]133;D;0\x07{PROMPT}").as_bytes());
    assert_eq!(
        t.blocks().iter().map(|b| b.id).collect::<Vec<_>>(),
        [51, 52]
    );
    assert!(t.block_output(51).unwrap().starts_with("line76\n"));
    t.scroll(Scroll::Top);
    assert_eq!(t.block_at(0), Some(51));
    assert_restores(&mut t, 20);
}

#[test]
fn many_blocks_stay_bounded() {
    let mut t = Terminal::new(Size { cols: 30, rows: 5 }, 10);
    for _ in 0..2000 {
        t.advance(command("c", "o\r\n", 0).as_bytes());
    }
    assert_eq!(t.blocks().last().unwrap().id, 2000);
    assert!(t.blocks().len() < 10);
}

#[test]
fn clear_screen() {
    let session = command("a", "1\r\n", 0) + &command("b", "2\r\n", 0);
    // `ED 2` moves the screen to the scrollback, marks included.
    let mut t = fed(30, 6, &session);
    t.advance(format!("\x1b[2J\x1b[H{PROMPT}").as_bytes());
    assert_eq!(marked(&t), [(3, "PS C:\\work>".into())]);
    assert_eq!(t.blocks().len(), 3);
    assert_eq!(t.block_output(2).as_deref(), Some("2"));
    // `ED 3` drops them for good.
    t.advance(b"\x1b[3J");
    assert_eq!(t.blocks().len(), 1);
    // Erasing in place leaves nothing of the old blocks once the prompt is drawn.
    let mut t = fed(30, 6, &session);
    t.advance(
        format!("{PROMPT}clear\r\n\x1b]133;C\x07\x1b[H\x1b[J\x1b]133;D;0\x07{PROMPT}").as_bytes(),
    );
    assert_eq!(t.blocks().iter().map(|b| b.id).collect::<Vec<_>>(), [4]);
    assert_eq!(marked(&t), [(4, "PS C:\\work>".into())]);
    // Full reset.
    t.advance(b"\x1bc");
    assert_eq!(marked(&t), []);
}

#[test]
fn alt_screen() {
    let mut t = fed(
        30,
        6,
        &(command("a", "1\r\n", 0) + PROMPT + "vim\r\n\x1b]133;C\x07"),
    );
    let before = rows(&t.frame());
    t.advance("\x1b[?1049h\x1b[Hfull\x1b]133;A\x07 screen".as_bytes());
    assert!(t.modes().alt_screen);
    assert_eq!(t.frame().marks, [None; 6]);
    assert_eq!(t.block_at(0), None);
    assert_eq!(t.blocks().len(), 2);
    assert_eq!(t.block_output(1).as_deref(), Some("1"));
    t.resize(Size { cols: 12, rows: 6 });
    t.resize(Size { cols: 30, rows: 6 });
    assert_restores(&mut t, 1000);
    t.advance(format!("\x1b[?1049l\x1b]133;D;0\x07{PROMPT}").as_bytes());
    assert_eq!(rows(&t.frame())[..3], before[..3]);
    assert_eq!(
        marked(&t).iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    // The end of a command is seen even if the program left the alternate screen on.
    t.advance(b"x\r\n\x1b]133;C\x07\x1b[?1049h\x1b]133;D;9\x07");
    assert_eq!(t.blocks()[2].status, BlockStatus::Finished(Some(9)));
}

#[test]
fn wide_and_combining_characters() {
    let t = fed(10, 3, "한e\u{301}👍\x1b[31mA");
    let frame = t.frame();
    assert_eq!(frame.cells.len(), 30);
    let summary: Vec<_> = frame.cells[..6].iter().map(|c| (c.ch, c.flags)).collect();
    let (wide, spacer) = (flags::WIDE, flags::WIDE_SPACER);
    assert_eq!(
        summary,
        [
            ('한', wide),
            (' ', spacer),
            ('e', 0),
            ('👍', wide),
            (' ', spacer),
            ('A', 0)
        ]
    );
    assert_eq!(frame.cells[2].combining.as_deref(), Some("\u{301}"));
    assert_eq!(frame.cells[5].fg, Color::Indexed(1));
    assert_eq!(frame.cursor.unwrap().pos, at(6, 0));
    // A wide character that does not fit moves to the next row.
    let mut t = fed(5, 3, "가나다");
    assert_eq!(rows(&t.frame())[..2], ["가나", "다"]);
    t.resize(Size { cols: 3, rows: 3 });
    t.scroll(Scroll::Top);
    assert_eq!(rows(&t.frame()), ["가", "나", "다"]);
    t.resize(Size { cols: 6, rows: 3 });
    assert_eq!(rows(&t.frame())[0], "가나다");
}

#[test]
fn colors_cursor_and_modes() {
    let mut t = term(10, 2);
    t.advance(
        b"\x1b[38;2;1;2;3;48;5;99;1;3;4;7;9mx\x1b[0m\x1b]8;;http://a/;b\x07L\x1b]8;;\x07\x1b[5 q",
    );
    let frame = t.frame();
    assert_eq!(
        (frame.cells[0].fg, frame.cells[0].bg),
        (Color::Rgb(1, 2, 3), Color::Indexed(99))
    );
    let style = flags::BOLD | flags::ITALIC | flags::UNDERLINE | flags::INVERSE | flags::STRIKEOUT;
    assert_eq!(frame.cells[0].flags, style);
    assert_eq!(frame.cells[1].flags, flags::HYPERLINK);
    assert_eq!(t.hyperlink_at(at(1, 0)).as_deref(), Some("http://a/;b"));
    assert_eq!(t.hyperlink_at(at(0, 0)), None);
    let cursor = frame.cursor.unwrap();
    assert_eq!((cursor.shape, cursor.blinking), (CursorShape::Beam, true));
    t.advance(
        b"\x1b]4;99;#ff0000\x07\x1b]11;rgb:10/20/30\x07\x1b[?25l\x1b[?1;1002;1006;2004;1004h\x1b=",
    );
    let frame = t.frame();
    assert_eq!(frame.cells[0].bg, Color::Rgb(255, 0, 0));
    assert_eq!(frame.cells[1].bg, Color::Rgb(0x10, 0x20, 0x30));
    assert_eq!(frame.cursor, None);
    let modes = t.modes();
    assert!(modes.app_cursor && modes.app_keypad && modes.mouse_drag && modes.mouse_sgr);
    assert!(modes.bracketed_paste && modes.focus_events && modes.alternate_scroll);
    assert!(!modes.mouse_click && !modes.mouse_motion);
    assert_restores(&mut t, 1000);
}

#[test]
fn cursor_position_ignores_visibility() {
    let mut t = fed(10, 3, "1\r\n2\r\n3\r\n4한\x1b[D\x1b[?25l");
    assert_eq!(t.frame().cursor, None);
    // On the second half of a wide character, the first half counts, as in `frame()`.
    assert_eq!(t.cursor_position(), Some(at(1, 2)));
    t.advance(b"\x1b[?25h");
    assert_eq!(
        t.cursor_position(),
        t.frame().cursor.map(|cursor| cursor.pos)
    );
    t.scroll(Scroll::Lines(1));
    assert_eq!(t.cursor_position(), None);
}

#[test]
fn synchronized_updates() {
    let mut t = term(20, 3);
    t.advance(format!("\x1b[?2026h\r\n{PROMPT}").as_bytes());
    assert!(t.synchronized());
    assert_eq!(marked(&t), [(1, "PS C:\\work>".into())]);
    t.advance(b"\x1b[?2026l");
    assert!(!t.synchronized());
}

#[test]
fn scrolling() {
    let mut t = term(10, 4);
    t.advance(
        (0..20)
            .map(|n| format!("\r\n{n}"))
            .collect::<String>()
            .as_bytes(),
    );
    let state = |t: &Terminal| (t.frame().display_offset, rows(&t.frame())[0].clone());
    assert_eq!(t.frame().history_len, 17);
    t.scroll(Scroll::Lines(3));
    assert_eq!(state(&t), (3, "13".into()));
    assert_eq!(t.frame().cursor, None);
    // The view stays put while output arrives.
    t.advance(b"\r\n20\r\n21");
    assert_eq!(state(&t), (5, "13".into()));
    t.scroll(Scroll::PageUp);
    assert_eq!(state(&t), (9, "9".into()));
    t.scroll(Scroll::Top);
    assert_eq!(state(&t), (19, "".into()));
    t.scroll(Scroll::Lines(-1));
    assert_eq!(state(&t), (18, "0".into()));
    t.scroll(Scroll::Lines(i32::MIN));
    assert_eq!(state(&t), (0, "18".into()));
    t.scroll(Scroll::Lines(i32::MAX));
    assert_eq!(t.frame().display_offset, 19);
    t.scroll(Scroll::PageDown);
    assert_eq!(t.frame().display_offset, 15);
    t.scroll(Scroll::Bottom);
    assert_eq!(t.frame().cursor.unwrap().pos, at(2, 3));
}

#[test]
fn selection() {
    let mut t = fed(10, 6, "hello world 한글 test\r\n  next\tz\r\n\r\nlast");
    // Rows: "hello worl", "d 한글 tes", "t", "  next  z", "", "last"
    let mut select = |kind, from: (u16, u16, bool), to: (u16, u16, bool)| {
        t.selection_start(kind, at(from.0, from.1), from.2);
        t.selection_update(at(to.0, to.1), to.2);
        t.selection_text()
    };
    let simple = SelectionKind::Simple;
    assert_eq!(
        select(simple, (0, 0, false), (0, 2, true)).as_deref(),
        Some("hello world 한글 test")
    );
    assert_eq!(
        select(simple, (0, 2, true), (6, 0, false)).as_deref(),
        Some("world 한글 test")
    );
    // Either half of a wide character selects all of it.
    assert_eq!(
        select(simple, (3, 1, false), (4, 1, true)).as_deref(),
        Some("한글")
    );
    assert_eq!(
        select(simple, (0, 3, false), (9, 5, true)).as_deref(),
        Some("  next\tz\n\nlast")
    );
    assert_eq!(select(simple, (2, 0, false), (2, 0, false)), None);
    let word = SelectionKind::Word;
    assert_eq!(
        select(word, (8, 0, false), (8, 0, false)).as_deref(),
        Some("world")
    );
    let line = SelectionKind::Line;
    let all = "hello world 한글 test";
    assert_eq!(
        select(line, (3, 1, false), (3, 1, false)).as_deref(),
        Some(all)
    );
    let block = SelectionKind::Block;
    assert_eq!(
        select(block, (2, 0, false), (4, 3, true)).as_deref(),
        Some("llo\n한글\n\nnex")
    );

    t.selection_start(simple, at(3, 1), false);
    t.selection_update(at(3, 1), true);
    assert_eq!(flagged(&t.frame(), flags::SELECTED), [(2, 1), (3, 1)]);
    t.selection_clear();
    assert_eq!(t.selection_text(), None);
    t.advance("\r\n".repeat(20).as_bytes());
    t.select_all();
    assert_eq!(
        t.selection_text().unwrap(),
        format!("{all}\n  next\tz\n\nlast")
    );
}

#[test]
fn search() {
    let mut t = fed(10, 4, "abc 한국어 ABC\r\n한국\r\nx\r\nabcabc\r\n끝");
    // Rows: "abc 한국어", " ABC", "한국", "x", "abcabc", "끝"
    assert_eq!(t.search("한국", true), 2);
    let frame = t.frame();
    assert_eq!(
        flagged(&frame, flags::SEARCH_ACTIVE),
        [(0, 0), (1, 0), (2, 0), (3, 0)]
    );
    assert_eq!(t.search_step(false), Some(0));
    let frame = t.frame();
    assert_eq!(
        flagged(&frame, flags::SEARCH_ACTIVE),
        [(4, 0), (5, 0), (6, 0), (7, 0)]
    );
    assert_eq!(flagged(&frame, flags::SEARCH_MATCH).len(), 8);

    // Case, and a match across a soft wrap.
    assert_eq!(t.search("abc", true), 3);
    assert_eq!(t.search("aBc", false), 4);
    let steps: Vec<_> = (0..5).map(|_| t.search_step(true).unwrap()).collect();
    assert_eq!(steps, [0, 1, 2, 3, 0]);
    assert_eq!(t.search_step(false), Some(3));
    assert_eq!(t.search("어 a", false), 1);
    assert_eq!(t.search("없음", false), 0);
    assert_eq!(t.search_step(true), None);

    // The active match follows its text through output and reflow.
    t.search("국어", true);
    t.advance("\r\n한국어".as_bytes());
    t.resize(Size { cols: 7, rows: 4 });
    assert_eq!(t.search_step(true), Some(1));
    assert_eq!(t.search_step(true), Some(0));
    assert!(
        !String::from_utf8(t.snapshot())
            .unwrap()
            .contains(&u64::MAX.to_string())
    );
    assert_eq!(t.search("", true), 0);
    assert_eq!(flagged(&t.frame(), flags::SEARCH_MATCH), []);
    assert_eq!(t.search_step(true), None);
}

#[test]
fn folding() {
    let output: String = (0..10).map(|n| format!("out{n}\r\n")).collect();
    let session = command("a", &output, 0) + &command("b", "tail", 0) + PROMPT;
    let mut t = fed(30, 6, &session);
    assert_eq!(t.frame().history_len, 7);
    let starts = |t: &Terminal| -> Vec<_> {
        let timeline = t.timeline();
        timeline.iter().map(|(b, at)| (b.id, *at)).collect()
    };
    assert_eq!(starts(&t), [(1, 0), (2, 11), (3, 12)]);
    assert!(!t.toggle_fold(3) && !t.toggle_fold(99));
    assert!(t.toggle_fold(1));
    assert_eq!(starts(&t), [(1, 0), (2, 1), (3, 2)]);
    let frame = t.frame();
    let prompt = "PS C:\\work>";
    let folded = [
        format!("{prompt} a"),
        format!("{prompt} b"),
        format!("tail{prompt}"),
    ];
    assert_eq!(rows(&frame)[..3], folded);
    assert_eq!(rows(&frame)[3..], ["", "", ""]);
    assert_eq!((frame.history_len, frame.display_offset), (0, 0));
    assert!(frame.marks[0].unwrap().folded && !frame.marks[1].unwrap().folded);
    assert_eq!(frame.cursor.unwrap().pos, at(16, 2));
    assert_eq!((t.block_at(1), t.block_at(2)), (Some(2), Some(3)));
    assert_eq!(t.block_output(1).unwrap().lines().count(), 10);
    // The row that the next prompt shares stays visible.
    assert!(t.toggle_fold(2));
    assert_eq!(rows(&t.frame())[..3], folded);
    t.toggle_fold(2);

    // Folds hold through output, reflow, the alternate screen and snapshots.
    t.advance(format!("c\r\n\x1b]133;C\x07{output}").as_bytes());
    assert_eq!(t.frame().history_len, 8);
    t.scroll(Scroll::Top);
    assert_eq!(rows(&t.frame())[..2], folded[..2]);
    assert_restores(&mut t, 1000);
    t.resize(Size { cols: 8, rows: 6 });
    t.resize(Size { cols: 30, rows: 6 });
    t.scroll(Scroll::Top);
    assert_eq!(rows(&t.frame())[..2], folded[..2]);
    t.advance(b"\x1b[?1049hhi\x1b[?1049l");
    t.scroll(Scroll::Top);
    assert_eq!(rows(&t.frame())[..2], folded[..2]);

    // Finding something inside a fold opens it.
    assert_eq!(t.search("out5", true), 2);
    assert!(t.blocks()[0].folded);
    t.search_step(false);
    assert!(!t.blocks()[0].folded);
    assert_eq!(flagged(&t.frame(), flags::SEARCH_ACTIVE).len(), 4);
}

#[test]
fn unfolding_keeps_the_prompt_in_place() {
    let output: String = (0..10).map(|n| format!("out{n}\r\n")).collect();
    let mut t = fed(30, 6, &(command("a", &output, 0) + PROMPT));
    t.toggle_fold(1);
    t.toggle_fold(1);
    assert_eq!(marked(&t)[0].0, 1);
    assert_eq!(rows(&t.frame())[1], "out0");
}

#[test]
fn snapshot_details() {
    let mut t = term(12, 4);
    let input = "\x1b]2;first\x07\x1b[22t\x1b]2;둘째\x07\
         long line 한글 that wraps\u{301} around\r\n\
         \x1b[41mred\x1b[K\x1b[0m\ttab\r\n\x1b[4:3;58;2;1;2;3mcurly\x1b[0m\r\n\
         \x1b(0qqq\x1b(B\x1b)0\x0eabc\r\n\x1b]8;id=x;http://h/\x07link\r\n\
         \x1b[3g\x1b[5G\x1bH\x1b[2;3r\x1b[?6h\x1b[2;4H\x1b[35;1m\x1b7\x1b[4h\x1b[20h";
    t.advance(input.as_bytes());
    let mut copy = assert_restores(&mut t, 1000);
    // Whatever comes next must have the same effect.
    for next in [
        "q\tz",
        "\x1b[3b",
        "\x1b8k",
        "\n\n\nend",
        "\x1b[23t",
        "\x1b[?6l\x1b[r\x0fj",
    ] {
        assert_eq!(t.advance(next.as_bytes()), copy.advance(next.as_bytes()));
        assert_eq!(t.frame(), copy.frame(), "{next:?}");
    }
    // A pending wrap.
    let mut t = fed(5, 3, "12345");
    let mut copy = assert_restores(&mut t, 1000);
    copy.advance(b"6");
    assert_eq!(rows(&copy.frame())[..2], ["12345", "6"]);
}

#[test]
fn private_sequences_need_a_fresh_terminal() {
    let forged = b"\x1b]7717;begin\x07\x1b]7717;b;5;f;0;0;-;-;-;-\x07";
    let mut t = fed(20, 3, "x");
    assert_eq!(t.advance(forged), []);
    let mut t = term(20, 3);
    t.advance(&t.snapshot());
    assert_eq!(t.advance(forged), []);
    assert!(t.blocks().is_empty());
}

#[test]
fn ids_match_between_host_and_ui() {
    let session: String = (0..5)
        .map(|n| command(&format!("c{n}"), "o\r\n", n))
        .collect();
    let mut host = fed(30, 6, &session);
    let mut ui = term(30, 6);
    let events = ui.advance(&host.snapshot());
    assert!(events.contains(&Event::Cwd("C:\\work".into())));
    assert!(events.contains(&Event::BlocksChanged));
    let more = format!("{PROMPT}\r\n\x1b]133;D\x07{}", command("z", "", 0));
    host.advance(more.as_bytes());
    ui.advance(more.as_bytes());
    assert_eq!(without_times(&host), without_times(&ui));
    assert_eq!(host.blocks().last().unwrap().id, 7);
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }
}

const PIECES: &[&str] = &[
    "hello ",
    "한글",
    "e\u{301}",
    "👍",
    "\u{301}",
    "\t",
    "\r",
    "\n",
    "\r\n",
    "\r\n",
    "\r\n",
    "\x08",
    "a somewhat longer piece of text ",
    "\x1b[A",
    "\x1b[3B",
    "\x1b[2C",
    "\x1b[4D",
    "\x1b[H",
    "\x1b[3;5H",
    "\x1b[J",
    "\x1b[1J",
    "\x1b[2J",
    "\x1b[3J",
    "\x1b[K",
    "\x1b[1K",
    "\x1b[2K",
    "\x1b[2L",
    "\x1b[M",
    "\x1b[3P",
    "\x1b[2@",
    "\x1b[4X",
    "\x1b[2S",
    "\x1b[T",
    "\x1bM",
    "\x1bD",
    "\x1b[2;4r",
    "\x1b[r",
    "\x1b[31;1m",
    "\x1b[48;5;120m",
    "\x1b[38;2;9;8;7;4:3m",
    "\x1b[0m",
    "\x1b]8;;http://x/\x07",
    "\x1b]8;;\x07",
    "\x1b[?1049h\x1b7",
    "\x1b[?1049l",
    "\x1b7",
    "\x1b8",
    "\x1b[?6h",
    "\x1b[?6l",
    "\x1b[?7l",
    "\x1b[?7h",
    "\x1b[4h",
    "\x1b[4l",
    "\x1b(0",
    "\x1b(B",
    "\x1b]133;A\x07",
    "\x1b]133;A\x07$ \x1b]133;B\x07",
    "\x1b]133;C\x07",
    "\x1b]133;D;0\x07",
    "\x1b]133;D\x1b\\",
    "\x1b]633;E;cmd\x07",
    "\x1b]9;9;C:\\x\x07",
    "\x1bH",
    "\x1b[g",
    "\x1b[?2026h",
    "\x1b[?2026l",
    "\x1bP+q\x1b\\",
    "\x1bc",
    "\x1b[22t",
    "\x1b]4;1;#102030\x07",
];

/// Random programs, chunked randomly, with snapshots and resizes at arbitrary points.
#[test]
fn random_streams() {
    let rounds = std::env::var("FUZZ_ROUNDS").map_or(400, |rounds| rounds.parse().unwrap());
    for seed in 1..=rounds {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed));
        let scrollback = [0, 3, 50][rng.below(3)];
        let size = |rng: &mut Rng| Size {
            cols: 2 + rng.below(24) as u16,
            rows: 1 + rng.below(8) as u16,
        };
        let mut whole = Terminal::new(size(&mut rng), scrollback);
        let mut chunked = Terminal::new(whole.size(), scrollback);
        for _ in 0..12 {
            let mut input = String::new();
            for _ in 0..rng.below(30) {
                input.push_str(PIECES[rng.below(PIECES.len())]);
            }
            whole.advance(input.as_bytes());
            let mut rest = input.as_bytes();
            while !rest.is_empty() {
                let (chunk, tail) = rest.split_at(1 + rng.below(rest.len()));
                chunked.advance(chunk);
                rest = tail;
                if rng.below(6) == 0 {
                    // Carry on with a copy, as a UI that attaches at this point does.
                    chunked = assert_restores(&mut chunked, scrollback);
                }
            }
            if rng.below(3) == 0 {
                let size = size(&mut rng);
                whole.resize(size);
                chunked.resize(size);
            }
            if rng.below(3) == 0
                && let Some(block) = whole.blocks().first()
            {
                assert_eq!(whole.toggle_fold(block.id), chunked.toggle_fold(block.id));
            }
            whole.search("한", true);
            whole.search_step(false);
            whole.search("", true);
            whole.selection_start(SelectionKind::Simple, at(1, 0), false);
            whole.selection_update(at(30, 9), true);
            whole.selection_text();
            whole.select_all();
            whole.selection_text();
            whole.selection_clear();
            for (id, folded) in whole.blocks().iter().map(|b| (b.id, b.folded)) {
                if chunked
                    .blocks()
                    .iter()
                    .any(|b| b.id == id && b.folded != folded)
                {
                    chunked.toggle_fold(id);
                }
            }
            assert_same(&mut whole, &mut chunked, &format!("seed {seed}"));
            assert_eq!(
                without_times(&whole),
                without_times(&chunked),
                "seed {seed}"
            );
        }
    }
}

#[test]
fn keyboard_protocol_is_reported_restored_and_cleaned_up() {
    let mut t = term(20, 4);
    assert_eq!(
        t.advance(b"\x1b[?u"),
        [Event::PtyWrite(b"\x1b[?0u".to_vec())]
    );
    // Only the implemented flag is granted.
    assert_eq!(
        t.advance(b"\x1b[>31u\x1b[?u"),
        [Event::PtyWrite(b"\x1b[?1u".to_vec())]
    );
    assert!(t.modes().disambiguate_keys);
    assert_restores(&mut t, 1000);

    // Each screen has its own modes.
    t.advance(b"\x1b[?1049h");
    assert!(!t.modes().disambiguate_keys);
    t.advance(b"\x1b[>1u");
    let mut copy = assert_restores(&mut t, 1000);
    assert!(copy.modes().disambiguate_keys);
    copy.advance(b"\x1b[<u");
    assert!(!copy.modes().disambiguate_keys);
    copy.advance(b"\x1b[?1049l");
    assert!(copy.modes().disambiguate_keys);

    // A program that died leaves them on until the shell takes over.
    t.advance(b"\x1b[?1049l\x1b]133;D;1\x07");
    assert!(!t.modes().disambiguate_keys);
}

#[test]
fn keyboard_mode_stack_is_bounded() {
    let mut t = term(20, 4);
    t.advance(&b"\x1b[>1u".repeat(20_000));
    assert!(t.modes().disambiguate_keys);
    t.advance(b"\x1b[<65535u");
    assert!(!t.modes().disambiguate_keys);
}

#[test]
fn a_program_overrides_the_default_cursor() {
    let mut t = term(20, 4);
    t.set_default_cursor(CursorShape::Beam, true);
    let cursor = |t: &Terminal| t.frame().cursor.map(|c| (c.shape, c.blinking));
    assert_eq!(cursor(&t), Some((CursorShape::Beam, true)));
    t.advance(b"\x1b[2 q");
    assert_eq!(cursor(&t), Some((CursorShape::Block, false)));

    // Its choice survives a snapshot even where it equals the built-in default.
    let mut copy = term(20, 4);
    copy.set_default_cursor(CursorShape::Beam, true);
    copy.advance(&t.snapshot());
    assert_eq!(cursor(&copy), Some((CursorShape::Block, false)));
    t.advance(b"\x1b[0 q");
    assert_eq!(cursor(&t), Some((CursorShape::Beam, true)));
}
