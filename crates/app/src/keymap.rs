//! User-visible commands and the key chords that trigger them.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::config::Style;
use crate::input::{self, KeyInput};

/// Every command a user can bind to a key or pick from the command palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    NewWindow,
    NewTab,
    /// Opens a tab with the n-th profile, counting from 1.
    NewTabWithProfile(u8),
    ProfileMenu,
    DuplicateTab,
    CloseTab,
    NextTab,
    PrevTab,
    /// Counts from 1.
    SelectTab(u8),
    LastTab,
    MoveTabLeft,
    MoveTabRight,
    SplitRight,
    SplitDown,
    ClosePane,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    NextPane,
    PrevPane,
    ResizeLeft,
    ResizeRight,
    ResizeUp,
    ResizeDown,
    ToggleZoom,
    /// Sends Ctrl+L, so the shell redraws its prompt at the top.
    ClearScreen,
    Copy,
    /// Copies if text is selected; otherwise the key belongs to the shell.
    CopyOrPassThrough,
    Paste,
    SelectAll,
    Search,
    SearchNext,
    SearchPrev,
    CommandPalette,
    FontIncrease,
    FontDecrease,
    FontReset,
    ScrollLineUp,
    ScrollLineDown,
    ScrollPageUp,
    ScrollPageDown,
    ScrollTop,
    ScrollBottom,
    PrevBlock,
    NextBlock,
    CopyBlockOutput,
    RerunBlock,
    ToggleFold,
    ToggleFullscreen,
    Minimize,
    /// Closes the window and leaves its shells running.
    DetachWindow,
    CloseAllSessions,
    /// Closes the window together with its shells.
    Quit,
    Settings,
    OpenConfig,
    /// Starts the separate file transfer program.
    OpenSftp,
}

/// Number of `SelectTab` and `NewTabWithProfile` variants listed in `Action::all`.
const MAX_TAB: u8 = 8;
const MAX_PROFILE: u8 = 9;

const SIMPLE_ACTIONS: &[(Action, &str, &str)] = &[
    (Action::NewWindow, "new_window", "새 창"),
    (Action::NewTab, "new_tab", "새 탭"),
    (
        Action::ProfileMenu,
        "profile_menu",
        "프로필을 골라 새 탭 열기",
    ),
    (Action::DuplicateTab, "duplicate_tab", "탭 복제"),
    (Action::CloseTab, "close_tab", "탭 닫기"),
    (Action::NextTab, "next_tab", "다음 탭"),
    (Action::PrevTab, "prev_tab", "이전 탭"),
    (Action::LastTab, "last_tab", "마지막 탭으로 이동"),
    (Action::MoveTabLeft, "move_tab_left", "탭을 왼쪽으로 옮기기"),
    (
        Action::MoveTabRight,
        "move_tab_right",
        "탭을 오른쪽으로 옮기기",
    ),
    (Action::SplitRight, "split_right", "오른쪽으로 창 분할"),
    (Action::SplitDown, "split_down", "아래로 창 분할"),
    (Action::ClosePane, "close_pane", "분할 창 닫기"),
    (Action::FocusLeft, "focus_left", "왼쪽 분할 창으로 이동"),
    (Action::FocusRight, "focus_right", "오른쪽 분할 창으로 이동"),
    (Action::FocusUp, "focus_up", "위쪽 분할 창으로 이동"),
    (Action::FocusDown, "focus_down", "아래쪽 분할 창으로 이동"),
    (Action::NextPane, "next_pane", "다음 분할 창"),
    (Action::PrevPane, "prev_pane", "이전 분할 창"),
    (
        Action::ResizeLeft,
        "resize_left",
        "분할 경계를 왼쪽으로 옮기기",
    ),
    (
        Action::ResizeRight,
        "resize_right",
        "분할 경계를 오른쪽으로 옮기기",
    ),
    (Action::ResizeUp, "resize_up", "분할 경계를 위로 옮기기"),
    (
        Action::ResizeDown,
        "resize_down",
        "분할 경계를 아래로 옮기기",
    ),
    (Action::ToggleZoom, "toggle_zoom", "분할 창 확대/복원"),
    (Action::ClearScreen, "clear_screen", "화면 지우기"),
    (Action::Copy, "copy", "복사"),
    (
        Action::CopyOrPassThrough,
        "copy_or_pass_through",
        "선택 영역이 있으면 복사",
    ),
    (Action::Paste, "paste", "붙여넣기"),
    (Action::SelectAll, "select_all", "모두 선택"),
    (Action::Search, "search", "검색"),
    (Action::SearchNext, "search_next", "다음 검색 결과"),
    (Action::SearchPrev, "search_prev", "이전 검색 결과"),
    (Action::CommandPalette, "command_palette", "명령 팔레트"),
    (Action::FontIncrease, "font_increase", "글자 크게"),
    (Action::FontDecrease, "font_decrease", "글자 작게"),
    (Action::FontReset, "font_reset", "글자 크기 초기화"),
    (Action::ScrollLineUp, "scroll_line_up", "한 줄 위로 스크롤"),
    (
        Action::ScrollLineDown,
        "scroll_line_down",
        "한 줄 아래로 스크롤",
    ),
    (
        Action::ScrollPageUp,
        "scroll_page_up",
        "한 페이지 위로 스크롤",
    ),
    (
        Action::ScrollPageDown,
        "scroll_page_down",
        "한 페이지 아래로 스크롤",
    ),
    (Action::ScrollTop, "scroll_top", "맨 위로 스크롤"),
    (Action::ScrollBottom, "scroll_bottom", "맨 아래로 스크롤"),
    (Action::PrevBlock, "prev_block", "이전 명령 블록"),
    (Action::NextBlock, "next_block", "다음 명령 블록"),
    (
        Action::CopyBlockOutput,
        "copy_block_output",
        "명령 블록 출력 복사",
    ),
    (Action::RerunBlock, "rerun_block", "명령 블록 다시 실행"),
    (Action::ToggleFold, "toggle_fold", "명령 블록 접기/펼치기"),
    (
        Action::ToggleFullscreen,
        "toggle_fullscreen",
        "전체 화면 전환",
    ),
    (Action::Minimize, "minimize", "창 최소화"),
    (
        Action::DetachWindow,
        "detach_window",
        "창만 닫고 세션은 유지",
    ),
    (
        Action::CloseAllSessions,
        "close_all_sessions",
        "이 창의 모든 세션 종료",
    ),
    (Action::Quit, "quit", "창과 세션 모두 종료"),
    (Action::Settings, "settings", "설정"),
    (Action::OpenConfig, "open_config", "설정 파일 열기"),
    (Action::OpenSftp, "open_sftp", "SFTP 파일 전송 열기"),
];

impl Action {
    /// Every action, including the numbered ones.
    pub fn all() -> Vec<Action> {
        SIMPLE_ACTIONS
            .iter()
            .map(|(action, ..)| *action)
            .chain((1..=MAX_PROFILE).map(Action::NewTabWithProfile))
            .chain((1..=MAX_TAB).map(Action::SelectTab))
            .collect()
    }

    /// Stable name used in the config file.
    pub fn id(self) -> String {
        match self {
            Action::NewTabWithProfile(n) => format!("new_tab_profile_{n}"),
            Action::SelectTab(n) => format!("select_tab_{n}"),
            simple => simple.entry().1.to_owned(),
        }
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Self::all().into_iter().find(|a| a.id() == id)
    }

    /// Korean name for menus and the command palette.
    pub fn label(self) -> String {
        match self {
            Action::NewTabWithProfile(n) => format!("{n}번 프로필로 새 탭 열기"),
            Action::SelectTab(n) => format!("{n}번 탭으로 이동"),
            simple => simple.entry().2.to_owned(),
        }
    }

    fn entry(self) -> &'static (Action, &'static str, &'static str) {
        SIMPLE_ACTIONS
            .iter()
            .find(|(action, ..)| *action == self)
            .expect("every simple action is listed (checked by a test)")
    }

    /// If true and nothing is selected, treat the key as unbound and send it to the shell.
    pub fn needs_selection(self) -> bool {
        self == Action::CopyOrPassThrough
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChordKey {
    /// Unshifted US character: `=` stands for the `=`/`+` key.
    Char(char),
    Named(NamedKey),
}

/// A key together with its modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub mods: ModifiersState,
    pub key: ChordKey,
}

const NAMED_KEYS: &[(&str, &str, NamedKey)] = &[
    ("up", "↑", NamedKey::ArrowUp),
    ("down", "↓", NamedKey::ArrowDown),
    ("left", "←", NamedKey::ArrowLeft),
    ("right", "→", NamedKey::ArrowRight),
    ("home", "Home", NamedKey::Home),
    ("end", "End", NamedKey::End),
    ("pageup", "PageUp", NamedKey::PageUp),
    ("pagedown", "PageDown", NamedKey::PageDown),
    ("insert", "Insert", NamedKey::Insert),
    ("delete", "Delete", NamedKey::Delete),
    ("backspace", "Backspace", NamedKey::Backspace),
    ("tab", "Tab", NamedKey::Tab),
    ("enter", "Enter", NamedKey::Enter),
    ("escape", "Esc", NamedKey::Escape),
    ("space", "Space", NamedKey::Space),
    ("f1", "F1", NamedKey::F1),
    ("f2", "F2", NamedKey::F2),
    ("f3", "F3", NamedKey::F3),
    ("f4", "F4", NamedKey::F4),
    ("f5", "F5", NamedKey::F5),
    ("f6", "F6", NamedKey::F6),
    ("f7", "F7", NamedKey::F7),
    ("f8", "F8", NamedKey::F8),
    ("f9", "F9", NamedKey::F9),
    ("f10", "F10", NamedKey::F10),
    ("f11", "F11", NamedKey::F11),
    ("f12", "F12", NamedKey::F12),
    ("f13", "F13", NamedKey::F13),
    ("f14", "F14", NamedKey::F14),
    ("f15", "F15", NamedKey::F15),
    ("f16", "F16", NamedKey::F16),
    ("f17", "F17", NamedKey::F17),
    ("f18", "F18", NamedKey::F18),
    ("f19", "F19", NamedKey::F19),
    ("f20", "F20", NamedKey::F20),
    ("f21", "F21", NamedKey::F21),
    ("f22", "F22", NamedKey::F22),
    ("f23", "F23", NamedKey::F23),
    ("f24", "F24", NamedKey::F24),
];

fn is_function_key(key: NamedKey) -> bool {
    NAMED_KEYS
        .iter()
        .any(|(name, _, k)| *k == key && name.starts_with('f'))
}

impl Chord {
    /// The chord of a key press, or `None` for a modifier alone and for keys that cannot be
    /// bound. Follows the same rules as [`Keymap::lookup_input`].
    pub fn from_input(event: &KeyInput, mods: ModifiersState) -> Option<Self> {
        let key = match &event.logical {
            Key::Named(key) => {
                NAMED_KEYS.iter().find(|(_, _, k)| k == key)?;
                ChordKey::Named(*key)
            }
            Key::Character(text) if text.is_ascii() && text.chars().count() == 1 => {
                let c = text.chars().next()?.to_ascii_lowercase();
                match input::us_unshift(c) {
                    Some(base) if mods.shift_key() => ChordKey::Char(base),
                    // `+` on the numpad.
                    _ if c == '+' => ChordKey::Char('='),
                    _ => ChordKey::Char(c),
                }
            }
            _ => ChordKey::Char(input::us_base_char(event.physical)?),
        };
        Some(Self { mods, key })
    }

    /// The spelling for the config file; [`parse_chord`] reads it back.
    pub fn spec(&self) -> String {
        let mut out = String::new();
        for (held, name) in [
            (self.mods.control_key(), "ctrl+"),
            (self.mods.alt_key(), "alt+"),
            (self.mods.shift_key(), "shift+"),
            (self.mods.super_key(), "win+"),
        ] {
            if held {
                out.push_str(name);
            }
        }
        match self.key {
            ChordKey::Char('-') => out.push_str("minus"),
            ChordKey::Char(',') => out.push_str("comma"),
            ChordKey::Char('.') => out.push_str("period"),
            ChordKey::Char(c) => out.push(c),
            ChordKey::Named(key) => {
                let entry = NAMED_KEYS.iter().find(|(_, _, k)| *k == key);
                out.push_str(entry.map_or("", |(name, ..)| name));
            }
        }
        out
    }
}

/// A change to the `[keys]` table: a chord as spelled there and its new value, or `None` to
/// remove the entry.
pub type KeyEdit = (String, Option<String>);

/// Binds a chord to an action, or frees it. Entries that spell the same chord differently go.
pub fn bind(
    style: Style,
    overrides: &BTreeMap<String, String>,
    chord: Chord,
    action: Option<Action>,
) -> Vec<KeyEdit> {
    let mut edits: Vec<KeyEdit> = overrides
        .keys()
        .filter(|spec| parse_chord(spec) == Ok(chord))
        .map(|spec| (spec.clone(), None))
        .collect();
    let bindings = default_bindings(style);
    let default = bindings.iter().find(|(c, _)| *c == chord).map(|(_, a)| *a);
    if default != action {
        let value = action.map_or_else(|| "none".to_owned(), Action::id);
        let spec = chord.spec();
        edits.retain(|(old, _)| *old != spec);
        edits.push((spec, Some(value)));
    }
    edits
}

/// Gives an action its default chords back, and takes away all others.
pub fn reset(style: Style, overrides: &BTreeMap<String, String>, action: Action) -> Vec<KeyEdit> {
    let defaults = default_bindings(style);
    overrides
        .iter()
        .filter(|(spec, id)| {
            let own = |chord| defaults.contains(&(chord, action));
            id.trim() == action.id() || parse_chord(spec).is_ok_and(own)
        })
        .map(|(spec, _)| (spec.clone(), None))
        .collect()
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.mods.control_key(), "Ctrl+"),
            (self.mods.alt_key(), "Alt+"),
            (self.mods.shift_key(), "Shift+"),
            (self.mods.super_key(), "Win+"),
        ] {
            if held {
                f.write_str(name)?;
            }
        }
        match self.key {
            ChordKey::Char(c) => write!(f, "{}", c.to_ascii_uppercase()),
            ChordKey::Named(key) => {
                let entry = NAMED_KEYS.iter().find(|(_, _, k)| *k == key);
                f.write_str(entry.map_or("?", |(_, label, _)| label))
            }
        }
    }
}

/// Parses a chord such as `ctrl+shift+t`, `alt+plus`, or `` ctrl+` ``.
/// The error is a Korean sentence.
pub fn parse_chord(spec: &str) -> Result<Chord, String> {
    let text = spec.trim().to_lowercase();
    let mut mods = ModifiersState::empty();
    let mut rest = text.as_str();
    // The key itself may be `+`, so stop splitting once only one character is left.
    while let Some((head, tail)) = rest
        .split_once('+')
        .filter(|(h, t)| !h.is_empty() && !t.is_empty())
    {
        mods |= match head.trim() {
            "ctrl" | "control" => ModifiersState::CONTROL,
            "shift" => ModifiersState::SHIFT,
            "alt" => ModifiersState::ALT,
            "win" | "super" => ModifiersState::SUPER,
            other => {
                return Err(format!(
                    "`{spec}`: `{other}`은(는) 알 수 없는 조합 키입니다"
                ));
            }
        };
        rest = tail.trim();
    }
    let name = match rest {
        "" => return Err(format!("`{spec}`: 키가 비어 있습니다")),
        "ctrl" | "control" | "shift" | "alt" | "win" | "super" => {
            return Err(format!(
                "`{spec}`: 조합 키만으로는 단축키를 만들 수 없습니다"
            ));
        }
        "plus" => "+",
        "minus" => "-",
        "comma" => ",",
        "period" => ".",
        "backquote" | "grave" => "`",
        "esc" => "escape",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "del" => "delete",
        "ins" => "insert",
        "return" => "enter",
        other => other,
    };

    let mut chars = name.chars();
    let key = match (chars.next(), chars.next()) {
        (Some('+'), None) => ChordKey::Char('='),
        (Some(c), None) if c.is_ascii_graphic() => match input::us_unshift(c) {
            // Typing this symbol takes Shift.
            Some(base) => {
                mods |= ModifiersState::SHIFT;
                ChordKey::Char(base)
            }
            None => ChordKey::Char(c),
        },
        _ => {
            let entry = NAMED_KEYS.iter().find(|(n, ..)| *n == name);
            let Some((_, _, key)) = entry else {
                return Err(format!("`{spec}`: `{name}`은(는) 알 수 없는 키입니다"));
            };
            ChordKey::Named(*key)
        }
    };

    let has_command_modifier =
        mods.intersects(ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SUPER);
    let usable = has_command_modifier
        || match key {
            ChordKey::Char(_) => false,
            ChordKey::Named(k) => is_function_key(k) || mods.shift_key() && k != NamedKey::Space,
        };
    if !usable {
        return Err(format!(
            "`{spec}`: 일반 입력을 막지 않도록 Ctrl, Alt, Win 중 하나와 함께 쓰세요"
        ));
    }
    Ok(Chord { mods, key })
}

/// Defaults follow Windows Terminal. The first chord of an action is shown in menus.
///
/// Plain Ctrl+letter keys stay with the shell, except Ctrl+C (only with a selection),
/// Ctrl+V and Ctrl+N, as Windows users expect.
const DEFAULTS: &[(&str, Action)] = &[
    ("ctrl+shift+n", Action::NewWindow),
    ("ctrl+shift+t", Action::NewTab),
    ("ctrl+n", Action::NewTab),
    ("ctrl+shift+space", Action::ProfileMenu),
    ("ctrl+shift+d", Action::DuplicateTab),
    ("ctrl+tab", Action::NextTab),
    ("ctrl+shift+tab", Action::PrevTab),
    ("ctrl+alt+9", Action::LastTab),
    ("ctrl+alt+shift+left", Action::MoveTabLeft),
    ("ctrl+alt+shift+right", Action::MoveTabRight),
    ("alt+shift+plus", Action::SplitRight),
    ("alt+shift+minus", Action::SplitDown),
    ("ctrl+shift+w", Action::ClosePane),
    ("alt+left", Action::FocusLeft),
    ("alt+right", Action::FocusRight),
    ("alt+up", Action::FocusUp),
    ("alt+down", Action::FocusDown),
    ("alt+shift+left", Action::ResizeLeft),
    ("alt+shift+right", Action::ResizeRight),
    ("alt+shift+up", Action::ResizeUp),
    ("alt+shift+down", Action::ResizeDown),
    ("ctrl+shift+z", Action::ToggleZoom),
    ("ctrl+shift+c", Action::Copy),
    ("ctrl+insert", Action::Copy),
    ("ctrl+c", Action::CopyOrPassThrough),
    ("ctrl+v", Action::Paste),
    ("ctrl+shift+v", Action::Paste),
    ("shift+insert", Action::Paste),
    ("ctrl+shift+a", Action::SelectAll),
    ("ctrl+shift+f", Action::Search),
    ("ctrl+f3", Action::SearchNext),
    ("ctrl+shift+f3", Action::SearchPrev),
    ("ctrl+shift+p", Action::CommandPalette),
    ("ctrl+plus", Action::FontIncrease),
    ("ctrl+shift+plus", Action::FontIncrease),
    ("ctrl+minus", Action::FontDecrease),
    ("ctrl+0", Action::FontReset),
    ("ctrl+shift+up", Action::ScrollLineUp),
    ("ctrl+shift+down", Action::ScrollLineDown),
    ("ctrl+shift+pageup", Action::ScrollPageUp),
    ("ctrl+shift+pagedown", Action::ScrollPageDown),
    ("ctrl+shift+home", Action::ScrollTop),
    ("ctrl+shift+end", Action::ScrollBottom),
    ("ctrl+alt+up", Action::PrevBlock),
    ("ctrl+alt+down", Action::NextBlock),
    ("ctrl+shift+o", Action::CopyBlockOutput),
    ("ctrl+shift+r", Action::RerunBlock),
    ("ctrl+shift+b", Action::ToggleFold),
    ("f11", Action::ToggleFullscreen),
    ("alt+enter", Action::ToggleFullscreen),
    ("ctrl+shift+q", Action::DetachWindow),
    ("ctrl+comma", Action::Settings),
];

/// The Mac shortcuts with Alt for Command, the key in the same place, and Ctrl+Alt
/// for Command+Option. They come before [`DEFAULTS`], which stay where they do not clash.
const MAC: &[(&str, Action)] = &[
    ("alt+n", Action::NewWindow),
    ("alt+t", Action::NewTab),
    ("alt+o", Action::ProfileMenu),
    ("alt+w", Action::ClosePane),
    ("ctrl+alt+w", Action::CloseTab),
    ("alt+right", Action::NextTab),
    ("alt+shift+]", Action::NextTab),
    ("alt+left", Action::PrevTab),
    ("alt+shift+[", Action::PrevTab),
    ("alt+9", Action::LastTab),
    ("alt+shift+left", Action::MoveTabLeft),
    ("alt+shift+right", Action::MoveTabRight),
    ("alt+d", Action::SplitRight),
    ("alt+shift+d", Action::SplitDown),
    ("alt+]", Action::NextPane),
    ("alt+[", Action::PrevPane),
    ("ctrl+alt+left", Action::FocusLeft),
    ("ctrl+alt+right", Action::FocusRight),
    ("ctrl+alt+up", Action::FocusUp),
    ("ctrl+alt+down", Action::FocusDown),
    ("ctrl+shift+left", Action::ResizeLeft),
    ("ctrl+shift+right", Action::ResizeRight),
    ("ctrl+shift+up", Action::ResizeUp),
    ("ctrl+shift+down", Action::ResizeDown),
    ("alt+shift+enter", Action::ToggleZoom),
    ("alt+k", Action::ClearScreen),
    ("alt+c", Action::Copy),
    ("alt+v", Action::Paste),
    ("alt+a", Action::SelectAll),
    ("alt+f", Action::Search),
    ("alt+g", Action::SearchNext),
    ("alt+shift+g", Action::SearchPrev),
    ("alt+shift+o", Action::CommandPalette),
    ("alt+plus", Action::FontIncrease),
    ("alt+shift+plus", Action::FontIncrease),
    ("alt+minus", Action::FontDecrease),
    ("alt+shift+minus", Action::FontDecrease),
    ("alt+0", Action::FontReset),
    ("alt+up", Action::ScrollLineUp),
    ("alt+down", Action::ScrollLineDown),
    ("alt+pageup", Action::ScrollPageUp),
    ("alt+pagedown", Action::ScrollPageDown),
    ("alt+home", Action::ScrollTop),
    ("alt+end", Action::ScrollBottom),
    ("alt+shift+up", Action::PrevBlock),
    ("alt+shift+down", Action::NextBlock),
    ("alt+shift+a", Action::CopyBlockOutput),
    ("alt+enter", Action::ToggleFullscreen),
    ("alt+m", Action::Minimize),
    ("alt+q", Action::Quit),
    ("alt+comma", Action::Settings),
];

/// All bindings of a style in display order.
pub fn default_bindings(style: Style) -> Vec<(Chord, Action)> {
    let parse = |spec: &str| parse_chord(spec).expect("default chords are valid");
    let mut out: Vec<(Chord, Action)> = match style {
        Style::Windows => Vec::new(),
        Style::Mac => MAC
            .iter()
            .map(|(spec, action)| (parse(spec), *action))
            .chain((1..=MAX_TAB).map(|n| (parse(&format!("alt+{n}")), Action::SelectTab(n))))
            .collect(),
    };
    for (chord, action) in windows_bindings() {
        if !out.iter().any(|(c, _)| *c == chord) {
            out.push((chord, action));
        }
    }
    out
}

fn windows_bindings() -> Vec<(Chord, Action)> {
    let numbered = |prefix: &str, n: u8, action: Action| (format!("{prefix}+{n}"), action);
    DEFAULTS
        .iter()
        .map(|(spec, action)| ((*spec).to_owned(), *action))
        .chain((1..=MAX_TAB).map(|n| numbered("ctrl+alt", n, Action::SelectTab(n))))
        .chain((1..=MAX_PROFILE).map(|n| numbered("ctrl+shift", n, Action::NewTabWithProfile(n))))
        .map(|(spec, action)| {
            (
                parse_chord(&spec).expect("default chords are valid"),
                action,
            )
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Keymap {
    map: HashMap<Chord, Action>,
    /// Bindings in display order; user bindings come first.
    order: Vec<(Chord, Action)>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(Style::Windows, &BTreeMap::new()).0
    }
}

impl Keymap {
    /// Applies user overrides (chord to action id, or `none` to unbind) to the defaults.
    /// Entries with problems are skipped and described in Korean.
    pub fn new(style: Style, overrides: &BTreeMap<String, String>) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        let mut user: Vec<(Chord, Option<Action>)> = Vec::new();
        for (spec, id) in overrides {
            let chord = match parse_chord(spec) {
                Ok(chord) => chord,
                Err(problem) => {
                    problems.push(problem);
                    continue;
                }
            };
            let id = id.trim();
            let action = if id == "none" {
                None
            } else if let Some(action) = Action::from_id(id) {
                Some(action)
            } else {
                problems.push(format!("`{spec}`: `{id}`은(는) 알 수 없는 동작입니다"));
                continue;
            };
            if user.iter().any(|(c, _)| *c == chord) {
                problems.push(format!("`{spec}`: {chord} 단축키가 두 번 지정되었습니다"));
                continue;
            }
            user.push((chord, action));
        }

        let mut order: Vec<_> = user
            .iter()
            .filter_map(|(chord, action)| Some((*chord, (*action)?)))
            .collect();
        order.extend(
            default_bindings(style)
                .into_iter()
                .filter(|(chord, _)| !user.iter().any(|(c, _)| c == chord)),
        );
        let map = order.iter().copied().collect();
        (Self { map, order }, problems)
    }

    /// Finds the action for a logical key. Prefer [`Keymap::lookup_input`], which also
    /// works when the active layout or IME does not report a Latin character.
    pub fn lookup(&self, key: &Key, mods: ModifiersState) -> Option<Action> {
        match key {
            Key::Named(named) => self.get(ChordKey::Named(*named), mods),
            Key::Character(text) => {
                let mut chars = text.chars();
                let (c, None) = (chars.next()?, chars.next()) else {
                    return None;
                };
                let c = jamo_to_latin(c).unwrap_or(c).to_lowercase().next()?;
                let base = match c {
                    // `+` needs no Shift on the numpad and on several layouts.
                    '+' => Some('='),
                    _ if mods.shift_key() => input::us_unshift(c),
                    _ => None,
                };
                self.get(ChordKey::Char(c), mods)
                    .or_else(|| self.get(ChordKey::Char(base?), mods))
            }
            _ => None,
        }
    }

    /// Finds the action for a key press, falling back to the key's physical position when
    /// the character is not Latin. AltGr text never triggers an action.
    pub fn lookup_input(&self, event: &KeyInput, mods: ModifiersState) -> Option<Action> {
        if !event.pressed || input::is_altgr_text(event, mods) {
            return None;
        }
        if let Some(action) = self.lookup(&event.logical, mods) {
            return Some(action);
        }
        // Everything left to try is a character key.
        if matches!(event.logical, Key::Named(named) if named != NamedKey::Process) {
            return None;
        }
        let ascii = |key: &Key| match key {
            Key::Character(c) => c.chars().next().filter(char::is_ascii),
            _ => None,
        };
        if ascii(&event.logical).is_none()
            && ascii(&event.unmodified).is_some()
            && let Some(action) = self.lookup(&event.unmodified, mods)
        {
            return Some(action);
        }
        let position = input::us_base_char(event.physical)?;
        // Digits sit on the same keys everywhere, but some layouts need Shift to type them.
        let has_latin = ascii(&event.logical).or(ascii(&event.unmodified)).is_some();
        if has_latin && !position.is_ascii_digit() {
            return None;
        }
        self.get(ChordKey::Char(position), mods)
    }

    fn get(&self, key: ChordKey, mods: ModifiersState) -> Option<Action> {
        self.map.get(&Chord { mods, key }).copied()
    }

    /// Every chord of an action, in display order.
    pub fn chords(&self, action: Action) -> impl Iterator<Item = Chord> + '_ {
        let own = move |(_, a): &&(Chord, Action)| *a == action;
        self.order.iter().filter(own).map(|(chord, _)| *chord)
    }

    pub fn action(&self, chord: Chord) -> Option<Action> {
        self.map.get(&chord).copied()
    }

    /// The chord to show next to an action, such as `Ctrl+Shift+T`.
    pub fn shortcut(&self, action: Action) -> Option<String> {
        let (chord, _) = self.order.iter().find(|(_, a)| *a == action)?;
        Some(chord.to_string())
    }
}

/// Maps a Hangul letter to the Latin letter on the same key (standard 2-beolsik layout).
fn jamo_to_latin(c: char) -> Option<char> {
    const JAMO: &str = "ㅂㅈㄷㄱㅅㅛㅕㅑㅐㅔㅁㄴㅇㄹㅎㅗㅓㅏㅣㅋㅌㅊㅍㅠㅜㅡㅃㅉㄸㄲㅆㅒㅖ";
    const LATIN: &str = "qwertyuiopasdfghjklzxcvbnmqwertop";
    let i = JAMO.chars().position(|j| j == c)?;
    LATIN.chars().nth(i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use winit::keyboard::{KeyCode, NativeKey, SmolStr};

    const SHIFT: ModifiersState = ModifiersState::SHIFT;
    const CTRL: ModifiersState = ModifiersState::CONTROL;
    const ALT: ModifiersState = ModifiersState::ALT;

    fn ch(c: &str) -> Key {
        Key::Character(SmolStr::new(c))
    }

    fn overrides(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn action_ids_are_unique_and_round_trip() {
        let all = Action::all();
        let ids: HashSet<_> = all.iter().map(|a| a.id()).collect();
        assert_eq!(ids.len(), all.len());
        for action in all {
            assert_eq!(Action::from_id(&action.id()), Some(action));
            assert!(!action.label().is_empty());
        }
        assert_eq!(Action::from_id("nope"), None);
    }

    #[test]
    fn defaults_do_not_conflict() {
        assert_eq!(
            default_bindings(Style::Windows).len(),
            windows_bindings().len()
        );
        let own: HashSet<_> = MAC.iter().map(|(c, _)| parse_chord(c).unwrap()).collect();
        assert_eq!(own.len(), MAC.len());
        let bindings = default_bindings(Style::Mac);
        let chords: HashSet<_> = bindings.iter().map(|(c, _)| *c).collect();
        assert_eq!(chords.len(), bindings.len());
        // `entry` panics for an action missing from the table.
        for (_, action) in bindings {
            assert!(!action.id().is_empty());
        }
    }

    #[test]
    fn chords_are_spelled_as_they_are_read() {
        for style in [Style::Windows, Style::Mac] {
            for (chord, _) in default_bindings(style) {
                assert_eq!(parse_chord(&chord.spec()), Ok(chord), "{chord}");
            }
        }
        let press = |key: &str, code, mods| {
            Chord::from_input(&KeyInput::press(ch(key), code), mods).unwrap()
        };
        for (chord, spec) in [
            (press("T", KeyCode::KeyT, CTRL | SHIFT), "ctrl+shift+t"),
            (press("ㅅ", KeyCode::KeyT, ALT), "alt+t"),
            (press("+", KeyCode::Equal, CTRL | SHIFT), "ctrl+plus"),
            (
                press("}", KeyCode::BracketRight, ALT | SHIFT),
                "alt+shift+]",
            ),
        ] {
            assert_eq!(chord.key, parse_chord(spec).unwrap().key, "{spec}");
        }
        let shift = KeyInput::press(Key::Named(NamedKey::Shift), KeyCode::ShiftLeft);
        assert_eq!(Chord::from_input(&shift, SHIFT), None);
    }

    #[test]
    fn bindings_are_edited() {
        let style = Style::Windows;
        let apply = |keys: &mut BTreeMap<String, String>, edits: Vec<KeyEdit>| {
            for (spec, value) in edits {
                match value {
                    Some(value) => _ = keys.insert(spec, value),
                    None => _ = keys.remove(&spec),
                }
            }
            let (keymap, problems) = Keymap::new(style, keys);
            assert_eq!(problems, Vec::<String>::new());
            keymap
        };
        let chord = |spec| parse_chord(spec).unwrap();
        let mut keys = overrides(&[("Shift+Ctrl+F", "new_tab")]);

        // Takes over the chord, however the old entry was spelled.
        let edits = bind(style, &keys, chord("ctrl+shift+f"), Some(Action::OpenSftp));
        let keymap = apply(&mut keys, edits);
        assert_eq!(keymap.action(chord("ctrl+shift+f")), Some(Action::OpenSftp));
        assert_eq!(keys.len(), 1);

        // Back to the default needs no entry; freeing a default one does.
        let edits = bind(style, &keys, chord("ctrl+shift+f"), Some(Action::Search));
        apply(&mut keys, edits);
        assert!(keys.is_empty());
        let edits = bind(style, &keys, chord("ctrl+shift+f"), None);
        let keymap = apply(&mut keys, edits);
        assert_eq!(keymap.chords(Action::Search).count(), 0);

        let edits = bind(style, &keys, chord("f7"), Some(Action::Search));
        apply(&mut keys, edits);
        let edits = reset(style, &keys, Action::Search);
        let keymap = apply(&mut keys, edits);
        assert!(keys.is_empty());
        let chords: Vec<_> = keymap.chords(Action::Search).collect();
        assert_eq!(chords, [chord("ctrl+shift+f")]);
    }

    #[test]
    fn shell_keys_are_left_alone() {
        let keymap = Keymap::default();
        for c in 'a'..='z' {
            let action = keymap.lookup(&ch(&c.to_string()), CTRL);
            match c {
                'c' => assert!(action.unwrap().needs_selection()),
                'v' => assert_eq!(action, Some(Action::Paste)),
                'n' => assert_eq!(action, Some(Action::NewTab)),
                _ => assert_eq!(action, None, "ctrl+{c}"),
            }
            assert_eq!(keymap.lookup(&ch(&c.to_string()), ALT), None, "alt+{c}");
        }
        assert_eq!(keymap.lookup(&ch("_"), CTRL | SHIFT), None);
        assert_eq!(keymap.lookup(&ch("t"), ModifiersState::empty()), None);
    }

    #[test]
    fn mac_shortcuts_use_alt_for_command() {
        let keymap = Keymap::new(Style::Mac, &BTreeMap::new()).0;
        for (key, mods, action) in [
            ("t", ALT, Action::NewTab),
            ("ㅅ", ALT, Action::NewTab),
            ("d", ALT, Action::SplitRight),
            ("D", ALT | SHIFT, Action::SplitDown),
            ("}", ALT | SHIFT, Action::NextTab),
            ("]", ALT, Action::NextPane),
            ("3", ALT, Action::SelectTab(3)),
            ("9", ALT, Action::LastTab),
            ("v", CTRL, Action::Paste),
            ("P", CTRL | SHIFT, Action::CommandPalette),
        ] {
            assert_eq!(keymap.lookup(&ch(key), mods), Some(action), "{key}");
        }
        assert_eq!(
            keymap.lookup(&Key::Named(NamedKey::ArrowLeft), ALT),
            Some(Action::PrevTab)
        );
        assert_eq!(keymap.shortcut(Action::NewTab).unwrap(), "Alt+T");
        // Word movement and the last argument stay with the shell.
        for c in ["b", "."] {
            assert_eq!(keymap.lookup(&ch(c), ALT), None, "alt+{c}");
        }
    }

    #[test]
    fn shifted_symbols_match_their_key() {
        let keymap = Keymap::default();
        assert_eq!(keymap.lookup(&ch("T"), CTRL | SHIFT), Some(Action::NewTab));
        assert_eq!(
            keymap.lookup(&ch("+"), ALT | SHIFT),
            Some(Action::SplitRight)
        );
        assert_eq!(
            keymap.lookup(&ch("_"), ALT | SHIFT),
            Some(Action::SplitDown)
        );
        assert_eq!(keymap.lookup(&ch("="), CTRL), Some(Action::FontIncrease));
        assert_eq!(keymap.lookup(&ch("+"), CTRL), Some(Action::FontIncrease));
        assert_eq!(
            keymap.lookup(&ch("!"), CTRL | SHIFT),
            Some(Action::NewTabWithProfile(1))
        );
        assert_eq!(
            keymap.lookup(&Key::Named(NamedKey::Tab), CTRL),
            Some(Action::NextTab)
        );
    }

    #[test]
    fn works_with_korean_input() {
        let keymap = Keymap::default();
        assert_eq!(keymap.lookup(&ch("ㅅ"), CTRL | SHIFT), Some(Action::NewTab));
        assert_eq!(keymap.lookup(&ch("ㅆ"), CTRL | SHIFT), Some(Action::NewTab));

        let ime = KeyInput {
            text: None,
            ..KeyInput::press(Key::Named(NamedKey::Process), KeyCode::KeyP)
        };
        assert_eq!(
            keymap.lookup_input(&ime, CTRL | SHIFT),
            Some(Action::CommandPalette)
        );
        let cyrillic = KeyInput::press(ch("е"), KeyCode::KeyT);
        assert_eq!(
            keymap.lookup_input(&cyrillic, CTRL | SHIFT),
            Some(Action::NewTab)
        );
    }

    #[test]
    fn physical_fallback_respects_latin_layouts() {
        let keymap = Keymap::default();
        // Dvorak: the key at US `T` types `y`.
        let dvorak = KeyInput::press(ch("y"), KeyCode::KeyT);
        assert_eq!(keymap.lookup_input(&dvorak, CTRL | SHIFT), None);
        // AZERTY: the `1` key types `&` without Shift.
        let azerty = KeyInput::press(ch("&"), KeyCode::Digit1);
        assert_eq!(
            keymap.lookup_input(&azerty, CTRL | ALT),
            Some(Action::SelectTab(1))
        );
        // Ctrl+Alt leaves winit's logical key unidentified on layouts without AltGr.
        let mut us = KeyInput::press(ch("2"), KeyCode::Digit2);
        us.logical = Key::Unidentified(NativeKey::Windows(0x32));
        us.text = None;
        assert_eq!(
            keymap.lookup_input(&us, CTRL | ALT),
            Some(Action::SelectTab(2))
        );
    }

    #[test]
    fn altgr_text_and_releases_do_not_trigger() {
        let keymap = Keymap::default();
        let mut key = KeyInput::press(ch("²"), KeyCode::Digit2);
        key.unmodified = ch("2");
        assert_eq!(keymap.lookup_input(&key, CTRL | ALT), None);
        let mut release = KeyInput::press(ch("t"), KeyCode::KeyT);
        release.pressed = false;
        assert_eq!(keymap.lookup_input(&release, CTRL | SHIFT), None);
    }

    #[test]
    fn user_overrides() {
        let (keymap, problems) = Keymap::new(
            Style::Windows,
            &overrides(&[
                ("ctrl+v", "none"),
                ("Ctrl + Shift + T", "close_tab"),
                ("ctrl+alt+t", "new_tab"),
            ]),
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(keymap.lookup(&ch("v"), CTRL), None);
        assert_eq!(
            keymap.lookup(&ch("t"), CTRL | SHIFT),
            Some(Action::CloseTab)
        );
        assert_eq!(keymap.shortcut(Action::NewTab).unwrap(), "Ctrl+Alt+T");
        assert_eq!(keymap.shortcut(Action::Paste).unwrap(), "Ctrl+Shift+V");
        assert_eq!(keymap.shortcut(Action::CloseAllSessions), None);
    }

    #[test]
    fn override_problems_are_reported_and_skipped() {
        let (keymap, problems) = Keymap::new(
            Style::Windows,
            &overrides(&[
                ("ctrl+shift+t", "fly"),
                ("hyper+x", "copy"),
                ("a", "copy"),
                ("shift+a", "copy"),
                ("ctrl+shift", "copy"),
                ("ctrl+nokey", "copy"),
                ("ctrl+pgup", "copy"),
                ("ctrl+pageup", "paste"),
            ]),
        );
        assert_eq!(problems.len(), 7, "{problems:#?}");
        assert_eq!(keymap.lookup(&ch("t"), CTRL | SHIFT), Some(Action::NewTab));
    }

    #[test]
    fn chord_parsing_and_display() {
        for (spec, shown) in [
            ("ctrl+shift+t", "Ctrl+Shift+T"),
            ("ctrl+`", "Ctrl+`"),
            ("ctrl++", "Ctrl+="),
            ("ctrl+?", "Ctrl+Shift+/"),
            ("win+esc", "Win+Esc"),
            ("f5", "F5"),
            ("alt+left", "Alt+←"),
        ] {
            assert_eq!(parse_chord(spec).unwrap().to_string(), shown, "{spec}");
        }
        for bad in [
            "",
            "+",
            "ctrl+",
            "++",
            "space",
            "shift+space",
            "enter",
            "ctrl+한",
        ] {
            assert!(parse_chord(bad).is_err(), "{bad:?}");
        }
    }
}
