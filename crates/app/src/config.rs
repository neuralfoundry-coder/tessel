//! User settings from `%APPDATA%\tessel\config.toml` (or `TESSEL_CONFIG`).
//!
//! Problems are reported in Korean with the line they are on.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::ops::{Range, RangeInclusive};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use render::{FontConfig, Theme};
use serde::{Deserialize, Deserializer, de};
use term_core::CursorShape;
use toml::Spanned;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows_sys::Win32::System::Registry as reg;
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};

use crate::keymap::parse_chord;

const DEFAULT_THEME: &str = "Tessel Dark";
const DEFAULT_PROFILE: &str = "Windows PowerShell";
pub const FONT_SIZES: RangeInclusive<f32> = 6.0..=72.0;
pub const LINE_HEIGHTS: RangeInclusive<f32> = 0.8..=2.0;
pub const PADDINGS: RangeInclusive<f32> = 0.0..=40.0;
/// Text on a background fainter than this could no longer be read.
pub const OPACITIES: RangeInclusive<f32> = 0.3..=1.0;
/// Upper bound chosen for memory: each line costs a few kilobytes in both processes.
pub const SCROLLBACKS: RangeInclusive<u32> = 100..=200_000;

/// Which terminal the shortcuts or the window follow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    #[default]
    Windows,
    Mac,
}

/// What Shift+Enter sends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShiftEnter {
    /// Whatever the running program can make out.
    #[default]
    Auto,
    Newline,
    Enter,
}

/// How the cursor looks until a program chooses for itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorConfig {
    pub shape: CursorShape,
    pub blink: bool,
}

/// What the close button of a window does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseButton {
    /// Ends the window and its shells.
    #[default]
    Quit,
    /// Hides the window; its shells keep running.
    Background,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub close_button: CloseButton,
    pub appearance: Style,
    pub shortcuts: Style,
    pub font: FontConfig,
    pub theme: String,
    /// Built-in themes plus the user's, which win on equal names.
    pub themes: BTreeMap<String, Theme>,
    pub default_profile: String,
    /// The user's profiles, then the detected ones.
    pub profiles: Vec<Profile>,
    pub scrollback: u32,
    /// Empty when the user turned the hotkey off.
    pub hotkey: String,
    pub persist_output: bool,
    pub copy_on_select: bool,
    /// Caps Lock switches between Hangul and English while a window has the focus.
    pub capslock_hangul: bool,
    /// Win+C and Win+V copy and paste while a window has the focus.
    pub win_copy_paste: bool,
    pub shift_enter: ShiftEnter,
    pub cursor: CursorConfig,
    /// Space around the text in addition to the usual margin, in points.
    pub padding: f32,
    /// Of the background; text stays opaque.
    pub opacity: f32,
    /// Key chord to action id; see [`crate::keymap::Keymap::new`].
    pub keys: BTreeMap<String, String>,
    /// Values that were not understood and replaced by their defaults.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    /// Program and arguments; never empty.
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
}

impl Default for Config {
    /// The settings used when no file exists, with the shells found on this PC.
    fn default() -> Self {
        Self::parse("").expect("an empty config is valid")
    }
}

impl Config {
    /// Reads the config file, writing a commented default one if there is none.
    /// On error, show the message and use `Config::default()`.
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&config_path()?)
    }

    pub fn load_from(path: &Path) -> anyhow::Result<Self> {
        match fs::read(path) {
            Ok(bytes) => Self::from_bytes(path, bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                write_default(path).with_context(|| {
                    format!("기본 설정 파일을 만들지 못했습니다: {}", path.display())
                })?;
                Self::parse(DEFAULT_CONFIG)
            }
            Err(e) => {
                Err(e).with_context(|| format!("설정 파일을 읽지 못했습니다: {}", path.display()))
            }
        }
    }

    fn from_bytes(path: &Path, bytes: Vec<u8>) -> anyhow::Result<Self> {
        let name = path.display();
        let text = String::from_utf8(bytes)
            .map_err(|_| anyhow!("설정 파일은 UTF-8로 저장해야 합니다: {name}"))?;
        // Notepad may add a byte order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        Self::parse(text).map_err(|e| anyhow!("설정 파일 오류 ({name}): {e}"))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        Self::parse_with(text, detect_profiles)
    }

    fn parse_with(text: &str, detect: impl FnOnce() -> Vec<Profile>) -> anyhow::Result<Self> {
        let raw: RawConfig = toml::from_str(text).map_err(|e| {
            let message = translate(e.message());
            match e.span() {
                Some(span) => at_line(text, &span, message),
                None => anyhow!(message),
            }
        })?;
        let fail = |span: &Range<usize>, message: String| at_line(text, span, message);

        let font = FontConfig {
            family: match raw.font.family {
                Some(f) if f.get_ref().trim().is_empty() => {
                    return Err(fail(&f.span(), "font.family가 비어 있습니다".into()));
                }
                Some(f) => f.into_inner().trim().to_owned(),
                None => "Cascadia Mono".to_owned(),
            },
            size_pt: in_range(text, "font.size", raw.font.size, FONT_SIZES, 11.0)?,
            line_height: in_range(
                text,
                "font.line_height",
                raw.font.line_height,
                LINE_HEIGHTS,
                1.0,
            )?,
        };
        let mut warnings = Vec::new();
        let close_button = match &raw.close_button {
            None => CloseButton::default(),
            Some(value) => match value.get_ref().as_str() {
                "quit" => CloseButton::Quit,
                "background" => CloseButton::Background,
                other => {
                    return Err(fail(
                        &value.span(),
                        format!("`{other}`은(는) 쓸 수 없습니다. quit 또는 background로 쓰세요"),
                    ));
                }
            },
        };
        // A style or theme that this version does not have must not void the other settings.
        let mut style = |value: Option<Spanned<String>>| {
            let Some(value) = value else {
                return Style::default();
            };
            match value.get_ref().as_str() {
                "windows" => Style::Windows,
                "mac" => Style::Mac,
                other => {
                    let message = format!(
                        "`{other}` 스타일이 없어 windows를 사용합니다. windows 또는 mac으로 쓰세요"
                    );
                    warnings.push(fail(&value.span(), message).to_string());
                    Style::default()
                }
            }
        };
        let appearance = style(raw.appearance);
        let shortcuts = style(raw.shortcuts);
        let one_of = |value: &Option<Spanned<String>>, known: &[&str]| match value {
            None => Ok(0),
            Some(value) => {
                let found = known.iter().position(|k| k == value.get_ref());
                found.ok_or_else(|| {
                    let message = format!(
                        "`{}`은(는) 쓸 수 없습니다. {} 중 하나로 쓰세요",
                        value.get_ref(),
                        known.join(", ")
                    );
                    fail(&value.span(), message)
                })
            }
        };
        let shift_enter = match one_of(&raw.shift_enter, &["auto", "newline", "enter"])? {
            0 => ShiftEnter::Auto,
            1 => ShiftEnter::Newline,
            _ => ShiftEnter::Enter,
        };
        let cursor = CursorConfig {
            shape: match one_of(&raw.cursor.shape, &["block", "beam", "underline"])? {
                0 => CursorShape::Block,
                1 => CursorShape::Beam,
                _ => CursorShape::Underline,
            },
            blink: raw.cursor.blink.unwrap_or(false),
        };
        let padding = in_range(text, "window.padding", raw.window.padding, PADDINGS, 0.0)?;
        let opacity = in_range(text, "window.opacity", raw.window.opacity, OPACITIES, 1.0)?;
        let scrollback = in_range(text, "scrollback", raw.scrollback, SCROLLBACKS, 10_000)?;

        let mut themes = builtin_themes();
        for (name, raw) in raw.themes {
            // A theme named like a built-in one changes only the given colors.
            let base = themes.get(&name).or_else(|| themes.get(DEFAULT_THEME));
            let theme = raw.over(base.expect("the default theme is built in"));
            themes.insert(name, theme);
        }
        let theme = match raw.theme {
            Some(name) if !themes.contains_key(name.get_ref()) => {
                let known: Vec<_> = themes.keys().map(String::as_str).collect();
                let message = format!(
                    "`{}` 테마가 없어 {DEFAULT_THEME}를 사용합니다. 사용할 수 있는 테마: {}",
                    name.get_ref(),
                    known.join(", ")
                );
                warnings.push(fail(&name.span(), message).to_string());
                DEFAULT_THEME.to_owned()
            }
            Some(name) => name.into_inner(),
            None => DEFAULT_THEME.to_owned(),
        };

        let mut profiles: Vec<Profile> = Vec::new();
        for entry in raw.profiles {
            let span = entry.span();
            let profile = entry.into_inner().check().map_err(|e| fail(&span, e))?;
            if profiles.iter().any(|p| p.name == profile.name) {
                let message = format!("`{}` 프로필이 두 번 정의되었습니다", profile.name);
                return Err(fail(&span, message));
            }
            profiles.push(profile);
        }
        if raw.detect_profiles.unwrap_or(true) {
            for profile in detect() {
                if !profiles.iter().any(|p| p.name == profile.name) {
                    profiles.push(profile);
                }
            }
        }
        let Some(first) = profiles.first() else {
            bail!("프로필이 하나도 없습니다. [[profiles]]를 추가하거나 detect_profiles를 켜세요");
        };
        let default_profile = match raw.default_profile {
            Some(name) if !profiles.iter().any(|p| p.name == *name.get_ref()) => {
                let known: Vec<_> = profiles.iter().map(|p| p.name.as_str()).collect();
                return Err(fail(
                    &name.span(),
                    format!(
                        "`{}` 프로필이 없습니다. 사용할 수 있는 프로필: {}",
                        name.get_ref(),
                        known.join(", ")
                    ),
                ));
            }
            Some(name) => name.into_inner(),
            None if profiles.iter().any(|p| p.name == DEFAULT_PROFILE) => {
                DEFAULT_PROFILE.to_owned()
            }
            None => first.name.clone(),
        };

        let hotkey = match raw.hotkey {
            Some(spec) => {
                if !spec.get_ref().trim().is_empty() {
                    parse_chord(spec.get_ref()).map_err(|e| fail(&spec.span(), e))?;
                }
                spec.into_inner().trim().to_owned()
            }
            None => "ctrl+`".to_owned(),
        };

        Ok(Self {
            close_button,
            appearance,
            shortcuts,
            font,
            theme,
            themes,
            default_profile,
            profiles,
            scrollback,
            hotkey,
            persist_output: raw.persist_output.unwrap_or(true),
            copy_on_select: raw.copy_on_select.unwrap_or(false),
            capslock_hangul: raw.capslock_hangul.unwrap_or(true),
            win_copy_paste: raw.win_copy_paste.unwrap_or(true),
            shift_enter,
            cursor,
            padding,
            opacity,
            keys: raw.keys,
            warnings,
        })
    }

    /// The selected theme.
    pub fn theme(&self) -> Theme {
        self.themes
            .get(&self.theme)
            .cloned()
            .unwrap_or_else(|| builtin_themes().remove(DEFAULT_THEME).expect("built in"))
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }
}

/// Path of the config file, whether or not it exists.
pub fn config_path() -> anyhow::Result<PathBuf> {
    let non_empty = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let path = match non_empty("TESSEL_CONFIG") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(non_empty("APPDATA").context("APPDATA 환경 변수가 없습니다")?)
            .join("tessel")
            .join("config.toml"),
    };
    std::path::absolute(&path).with_context(|| format!("잘못된 경로입니다: {}", path.display()))
}

/// A change to one setting. The path is that of its key, such as `["font", "size"]`.
#[derive(Clone, Debug)]
pub struct Edit {
    pub path: Vec<String>,
    /// `None` removes the setting, or a whole table.
    pub value: Option<toml_edit::Value>,
}

impl Edit {
    /// `key` is a plain name or `table.name`.
    pub fn set(key: &str, value: impl Into<toml_edit::Value>) -> Self {
        Self::at(key.split('.'), Some(value.into()))
    }

    pub fn at<S: Into<String>>(
        path: impl IntoIterator<Item = S>,
        value: Option<toml_edit::Value>,
    ) -> Self {
        Self {
            path: path.into_iter().map(Into::into).collect(),
            value,
        }
    }
}

/// Changes settings in the file and leaves the rest as the user wrote it. Returns the
/// new settings; the other windows notice the change by themselves.
pub fn update(edits: &[Edit]) -> anyhow::Result<Config> {
    let path = config_path()?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => DEFAULT_CONFIG.to_owned(),
        Err(e) => return Err(e).context("설정 파일을 읽지 못했습니다"),
    };
    let text = with_edits(text.trim_start_matches('\u{feff}'), edits)?;
    let config = Config::parse(&text)?;
    // Each window writes its own file, so that two at once cannot mix their contents.
    let temp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    fs::write(&temp, text)?;
    fs::rename(&temp, &path).context("설정 파일을 저장하지 못했습니다")?;
    Ok(config)
}

fn with_edits(text: &str, edits: &[Edit]) -> anyhow::Result<String> {
    let mut file: toml_edit::DocumentMut = text
        .parse()
        .context("설정 파일에 오류가 있어 바꿀 수 없습니다")?;
    for edit in edits {
        apply_edit(file.as_table_mut(), &edit.path, edit.value.clone())?;
    }
    Ok(file.to_string())
}

fn apply_edit(
    table: &mut dyn toml_edit::TableLike,
    path: &[String],
    value: Option<toml_edit::Value>,
) -> anyhow::Result<()> {
    let (name, rest) = path.split_first().context("빈 설정 이름입니다")?;
    if rest.is_empty() {
        let Some(mut value) = value else {
            table.remove(name);
            return Ok(());
        };
        // Keeps a comment behind the old value.
        if let Some(old) = table.get(name).and_then(toml_edit::Item::as_value) {
            *value.decor_mut() = old.decor().clone();
        }
        table.insert(name, toml_edit::Item::Value(value));
        return Ok(());
    }
    if !table.contains_key(name) {
        if value.is_none() {
            return Ok(());
        }
        let mut new = toml_edit::Table::new();
        // Shows only the inner header, such as `[themes.x]`.
        new.set_implicit(rest.len() > 1);
        table.insert(name, toml_edit::Item::Table(new));
    }
    let inner = table
        .get_mut(name)
        .and_then(toml_edit::Item::as_table_like_mut)
        .with_context(|| format!("`{name}` 항목이 표가 아니어서 바꿀 수 없습니다"))?;
    apply_edit(inner, rest, value)
}

/// `#rrggbb`, as in the config file.
pub fn hex(color: [u8; 3]) -> String {
    let [r, g, b] = color;
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub fn parse_hex(text: &str) -> Option<[u8; 3]> {
    HexColor::parse(text).map(|color| color.0)
}

/// Edits that write every color of a theme under a name.
pub fn theme_edits(name: &str, theme: &Theme) -> Vec<Edit> {
    let mut edits: Vec<Edit> = [
        ("fg", theme.fg),
        ("bg", theme.bg),
        ("cursor", theme.cursor),
        ("selection", theme.selection),
        ("search", theme.search),
        ("search_active", theme.search_active),
    ]
    .into_iter()
    .map(|(key, color)| Edit::at(["themes", name, key], Some(hex(color).into())))
    .collect();
    let ansi: toml_edit::Array = theme.ansi.iter().map(|c| hex(*c)).collect();
    edits.push(Edit::at(["themes", name, "ansi"], Some(ansi.into())));
    edits
}

/// The theme that ships under this name.
pub fn builtin_theme(name: &str) -> Option<Theme> {
    builtin_themes().remove(name)
}

fn write_default(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Never overwrite a file that appeared in the meantime.
    match fs::File::create_new(path) {
        Ok(mut file) => file.write_all(DEFAULT_CONFIG.as_bytes()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

fn at_line(text: &str, span: &Range<usize>, message: String) -> anyhow::Error {
    let before = &text.as_bytes()[..span.start.min(text.len())];
    let line = 1 + before.iter().filter(|b| **b == b'\n').count();
    anyhow!("{line}번째 줄: {message}")
}

/// Translates the parser messages a user is most likely to meet.
fn translate(message: &str) -> String {
    let quoted = |rest: &str| rest.split('`').nth(1).unwrap_or(rest).to_owned();
    if let Some(rest) = message.strip_prefix("unknown field ") {
        format!("알 수 없는 항목 `{}`", quoted(rest))
    } else if let Some(rest) = message.strip_prefix("missing field ") {
        format!("`{}` 항목이 필요합니다", quoted(rest))
    } else if let Some(rest) = message.strip_prefix("invalid type: ") {
        format!("값의 형식이 맞지 않습니다 ({rest})")
    } else if message.starts_with("duplicate key") {
        "같은 항목이 두 번 나옵니다".to_owned()
    } else if message.is_ascii() {
        format!("TOML 문법 오류 ({message})")
    } else {
        // Written by this module.
        message.to_owned()
    }
}

fn in_range<T: PartialOrd + std::fmt::Display>(
    text: &str,
    name: &str,
    value: Option<Spanned<T>>,
    range: RangeInclusive<T>,
    default: T,
) -> anyhow::Result<T> {
    match value {
        None => Ok(default),
        Some(value) if range.contains(value.get_ref()) => Ok(value.into_inner()),
        Some(value) => {
            let (min, max) = (range.start(), range.end());
            let message = format!("{name}은(는) {min}에서 {max} 사이여야 합니다");
            Err(at_line(text, &value.span(), message))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    close_button: Option<Spanned<String>>,
    appearance: Option<Spanned<String>>,
    shortcuts: Option<Spanned<String>>,
    theme: Option<Spanned<String>>,
    default_profile: Option<Spanned<String>>,
    detect_profiles: Option<bool>,
    scrollback: Option<Spanned<u32>>,
    hotkey: Option<Spanned<String>>,
    persist_output: Option<bool>,
    copy_on_select: Option<bool>,
    capslock_hangul: Option<bool>,
    win_copy_paste: Option<bool>,
    shift_enter: Option<Spanned<String>>,
    #[serde(default)]
    cursor: RawCursor,
    #[serde(default)]
    window: RawWindow,
    #[serde(default)]
    font: RawFont,
    #[serde(default)]
    profiles: Vec<Spanned<RawProfile>>,
    #[serde(default)]
    themes: BTreeMap<String, RawTheme>,
    #[serde(default)]
    keys: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFont {
    family: Option<Spanned<String>>,
    size: Option<Spanned<f32>>,
    line_height: Option<Spanned<f32>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCursor {
    shape: Option<Spanned<String>>,
    blink: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWindow {
    padding: Option<Spanned<f32>>,
    opacity: Option<Spanned<f32>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    name: String,
    command: Vec<String>,
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

impl RawProfile {
    fn check(self) -> Result<Profile, String> {
        let name = self.name.trim().to_owned();
        if name.is_empty() {
            return Err("프로필의 name이 비어 있습니다".into());
        }
        if self
            .command
            .first()
            .is_none_or(|program| program.trim().is_empty())
        {
            return Err(format!("`{name}` 프로필의 command가 비어 있습니다"));
        }
        if let Some(key) = self
            .env
            .keys()
            .find(|k| k.is_empty() || k.contains(['=', '\0']))
        {
            return Err(format!(
                "`{name}` 프로필의 환경 변수 이름 `{key}`이(가) 잘못되었습니다"
            ));
        }
        let cwd = self
            .cwd
            .filter(|cwd| !cwd.trim().is_empty())
            .map(|cwd| expand_path(cwd.trim(), |name| std::env::var(name).ok()));
        Ok(Profile {
            name,
            argv: self.command,
            cwd,
            env: self.env,
        })
    }
}

/// Expands a leading `~` and `%NAME%`. Unknown variables stay as written.
fn expand_path(path: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let mut rest = path;
    let mut out = String::new();
    if let Some(tail) = path.strip_prefix('~')
        && (tail.is_empty() || tail.starts_with(['/', '\\']))
        && let Some(home) = var("USERPROFILE")
    {
        out.push_str(&home);
        rest = tail;
    }
    while let Some((before, tail)) = rest.split_once('%') {
        out.push_str(before);
        match tail
            .split_once('%')
            .and_then(|(name, after)| Some((var(name)?, after)))
        {
            Some((value, after)) => {
                out.push_str(&value);
                rest = after;
            }
            None => {
                out.push('%');
                rest = tail;
            }
        }
    }
    out + rest
}

/// A color written as `#rrggbb` or `#rgb`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HexColor([u8; 3]);

impl HexColor {
    fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        match hex.len() {
            6 => Some(Self([(value >> 16) as u8, (value >> 8) as u8, value as u8])),
            3 => Some(Self(
                [8, 4, 0].map(|shift| (value >> shift & 0xf) as u8 * 0x11),
            )),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            de::Error::custom(format!(
                "`{text}`은(는) 색상이 아닙니다. #rrggbb 형식으로 쓰세요"
            ))
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTheme {
    fg: Option<HexColor>,
    bg: Option<HexColor>,
    cursor: Option<HexColor>,
    selection: Option<HexColor>,
    search: Option<HexColor>,
    search_active: Option<HexColor>,
    ansi: Option<[HexColor; 16]>,
}

impl RawTheme {
    fn over(self, base: &Theme) -> Theme {
        let pick = |color: Option<HexColor>, base: [u8; 3]| color.map_or(base, |c| c.0);
        Theme {
            fg: pick(self.fg, base.fg),
            bg: pick(self.bg, base.bg),
            cursor: pick(self.cursor, base.cursor),
            selection: pick(self.selection, base.selection),
            search: pick(self.search, base.search),
            search_active: pick(self.search_active, base.search_active),
            ansi: self.ansi.map_or(base.ansi, |colors| colors.map(|c| c.0)),
        }
    }
}

/// Name, then fg, bg, cursor, selection, search, search_active, then the 16 ANSI colors.
type BuiltinTheme = (&'static str, [u32; 6], [u32; 16]);

#[rustfmt::skip]
const BUILTIN_THEMES: &[BuiltinTheme] = &[
    ("Tessel Dark",
        [0xd8dee9, 0x14171f, 0x7cc7ff, 0x2f4560, 0x5c4a1e, 0xb8791a],
        [0x2a2f3a, 0xf0717a, 0x8fd18a, 0xe8c26e, 0x74aef6, 0xc793ea, 0x68cdd0, 0xc5ccd9,
         0x667085, 0xff8f96, 0xa9e5a3, 0xf7d78c, 0x96c4ff, 0xdbb0f7, 0x8ae3e5, 0xf4f6fa]),
    ("Tessel Light",
        [0x2b303b, 0xfafbfc, 0x1769c2, 0xc5dcf5, 0xfbe6a2, 0xf5b83d],
        [0x2b303b, 0xc0303c, 0x2d7d32, 0x8a6100, 0x1f63c0, 0x8a3fb0, 0x0b7580, 0x8a92a0,
         0x5d6675, 0xd83f4b, 0x35913b, 0xa17200, 0x2b77de, 0xa04fc9, 0x0e8895, 0xaab1bd]),
    ("Catppuccin Mocha",
        [0xcdd6f4, 0x1e1e2e, 0xf5e0dc, 0x45475a, 0x3e5767, 0xb35c7a],
        [0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
         0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8]),
    ("Catppuccin Latte",
        [0x4c4f69, 0xeff1f5, 0xdc8a78, 0xccced7, 0xa9daf0, 0xf0a0b2],
        [0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be,
         0x6c6f85, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc]),
    ("Dracula",
        [0xf8f8f2, 0x282a36, 0xf8f8f2, 0x44475a, 0x6b5b2e, 0xb8742f],
        [0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
         0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff]),
    ("Gruvbox Dark",
        [0xebdbb2, 0x282828, 0xebdbb2, 0x504945, 0x6b5518, 0xaf5f0e],
        [0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
         0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2]),
    ("Nord",
        [0xd8dee9, 0x2e3440, 0xd8dee9, 0x434c5e, 0x5b6236, 0xa0663a],
        [0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
         0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4]),
    ("One Dark",
        [0xabb2bf, 0x282c34, 0x528bff, 0x3e4451, 0x514424, 0x8a5a1c],
        [0x282c34, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
         0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff]),
    ("One Light",
        [0x383a42, 0xfafafa, 0x526fff, 0xd7dae0, 0xf6e3a1, 0xf0b44c],
        [0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xa0a1a7,
         0x696c77, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xc2c3c7]),
    ("Solarized Dark",
        [0x93a1a1, 0x002b36, 0x93a1a1, 0x0d4a59, 0x4a4a10, 0x8a4a14],
        [0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
         0x586e75, 0xcb4b16, 0x859900, 0xb58900, 0x268bd2, 0x6c71c4, 0x2aa198, 0xfdf6e3]),
    ("Solarized Light",
        [0x586e75, 0xfdf6e3, 0x586e75, 0xe3dcc6, 0xf3dd92, 0xefb46a],
        [0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0x93a1a1,
         0x586e75, 0xcb4b16, 0x859900, 0xb58900, 0x268bd2, 0x6c71c4, 0x2aa198, 0x839496]),
    ("Tokyo Night",
        [0xc0caf5, 0x1a1b26, 0xc0caf5, 0x33467c, 0x4f4524, 0x9a5c1e],
        [0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
         0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5]),
];

fn builtin_themes() -> BTreeMap<String, Theme> {
    let rgb = |c: u32| [(c >> 16) as u8, (c >> 8) as u8, c as u8];
    BUILTIN_THEMES
        .iter()
        .map(|(name, base, ansi)| {
            let [fg, bg, cursor, selection, search, search_active] = base.map(rgb);
            let ansi = ansi.map(rgb);
            let theme = Theme {
                fg,
                bg,
                cursor,
                selection,
                search,
                search_active,
                ansi,
            };
            ((*name).to_owned(), theme)
        })
        .collect()
}

/// Shells found on this PC, starting with the ones that ship with Windows.
fn detect_profiles() -> Vec<Profile> {
    // App execution aliases such as the Store's pwsh.exe cannot be opened, only listed.
    let exists = |path: &Path| fs::symlink_metadata(path).is_ok();
    detect_profiles_with(|name| std::env::var_os(name), exists, wsl_distributions())
}

fn detect_profiles_with(
    env: impl Fn(&str) -> Option<OsString>,
    exists: impl Fn(&Path) -> bool,
    distributions: Vec<String>,
) -> Vec<Profile> {
    let dir = |name: &str| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let system = dir("SystemRoot")
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("System32");
    let search_path: Vec<PathBuf> = env("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let first = |candidates: Vec<PathBuf>| candidates.into_iter().find(|p| exists(p));
    let profile = |name: &str, program: PathBuf, args: &[&str]| Profile {
        name: name.to_owned(),
        argv: std::iter::once(program.to_string_lossy().into_owned())
            .chain(args.iter().map(|a| (*a).to_owned()))
            .collect(),
        cwd: None,
        env: BTreeMap::new(),
    };

    let mut out = vec![
        profile(
            DEFAULT_PROFILE,
            system.join("WindowsPowerShell\\v1.0\\powershell.exe"),
            &["-NoLogo"],
        ),
        profile("명령 프롬프트", system.join("cmd.exe"), &[]),
    ];

    let mut pwsh: Vec<_> = dir("ProgramFiles")
        .map(|d| d.join("PowerShell\\7\\pwsh.exe"))
        .into_iter()
        .collect();
    pwsh.extend(search_path.iter().map(|d| d.join("pwsh.exe")));
    pwsh.extend(dir("LOCALAPPDATA").map(|d| d.join("Microsoft\\WindowsApps\\pwsh.exe")));
    if let Some(path) = first(pwsh) {
        out.push(profile("PowerShell", path, &["-NoLogo"]));
    }

    let wsl = system.join("wsl.exe");
    if exists(&wsl) {
        for name in distributions {
            out.push(profile(
                &format!("WSL: {name}"),
                wsl.clone(),
                &["-d", &name],
            ));
        }
    }

    let mut git: Vec<PathBuf> = [
        dir("ProgramFiles"),
        dir("ProgramFiles(x86)"),
        dir("LOCALAPPDATA").map(|d| d.join("Programs")),
    ]
    .into_iter()
    .flatten()
    .map(|d| d.join("Git"))
    .collect();
    // `Git\cmd` is on PATH after a custom install. A bash.exe on PATH may be WSL's.
    git.extend(
        search_path
            .iter()
            .filter(|d| exists(&d.join("git.exe")))
            .filter_map(|d| d.parent().map(Path::to_path_buf)),
    );
    if let Some(path) = first(git.into_iter().map(|d| d.join("bin\\bash.exe")).collect()) {
        out.push(profile("Git Bash", path, &["--login", "-i"]));
    }
    out
}

/// Installed WSL distributions from the registry; asking wsl.exe could start the VM.
fn wsl_distributions() -> Vec<String> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let root = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss");
    let value_name = wide("DistributionName");
    let mut names = Vec::new();
    // SAFETY: every string is NUL-terminated, every buffer length matches its buffer, and
    // the key is closed after its last use.
    unsafe {
        let mut key = std::ptr::null_mut();
        if reg::RegOpenKeyExW(
            reg::HKEY_CURRENT_USER,
            root.as_ptr(),
            0,
            reg::KEY_READ,
            &mut key,
        ) != ERROR_SUCCESS
        {
            return names;
        }
        for index in 0.. {
            let mut subkey = [0u16; 256];
            let mut len = subkey.len() as u32;
            let status = reg::RegEnumKeyExW(
                key,
                index,
                subkey.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if status != ERROR_SUCCESS {
                break;
            }
            let mut value = [0u16; 256];
            let mut bytes = size_of_val(&value) as u32;
            let status = reg::RegGetValueW(
                key,
                subkey.as_ptr(),
                value_name.as_ptr(),
                reg::RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                value.as_mut_ptr().cast(),
                &mut bytes,
            );
            if status == ERROR_SUCCESS {
                let len = value.iter().position(|c| *c == 0).unwrap_or(value.len());
                names.push(String::from_utf16_lossy(&value[..len]));
            }
        }
        reg::RegCloseKey(key);
    }
    // Docker's internal distributions have no usable shell.
    names.retain(|name| !name.is_empty() && !name.starts_with("docker-desktop"));
    names.sort();
    names
}

/// How long the file must be quiet before it is read again.
const DEBOUNCE: Duration = Duration::from_millis(150);
/// Reload anyway after this long if the folder never goes quiet.
const MAX_DEBOUNCE: Duration = Duration::from_secs(2);
/// Attempts to read a file that an editor still holds or is replacing.
const READ_ATTEMPTS: u32 = 10;

/// Watches the config file until dropped.
#[derive(Debug)]
pub struct Watcher {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct Event(HANDLE);

// SAFETY: an event handle can be used and closed from any thread.
unsafe impl Send for Event {}
// SAFETY: as above; no method changes the handle itself.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> std::io::Result<Self> {
        // SAFETY: null attributes and name are allowed.
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if handle.is_null() {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value.
        unsafe { CloseHandle(self.0) };
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: `self.stop` keeps the event open.
        unsafe { SetEvent(self.stop.0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Calls `on_change` on a background thread with the new config, or an error to show,
/// each time the file's content changes. Dropping the watcher waits for a running callback.
pub fn watch(
    on_change: impl Fn(anyhow::Result<Config>) + Send + 'static,
) -> anyhow::Result<Watcher> {
    watch_path(config_path()?, on_change)
}

/// Like [`watch`], for a given file.
pub fn watch_path(
    path: PathBuf,
    on_change: impl Fn(anyhow::Result<Config>) + Send + 'static,
) -> anyhow::Result<Watcher> {
    let dir = path.parent().context("설정 파일 경로에 폴더가 없습니다")?;
    fs::create_dir_all(dir)
        .with_context(|| format!("설정 폴더를 만들지 못했습니다: {}", dir.display()))?;
    // Watching the folder rather than the file survives editors that replace the file.
    let changes = FolderChanges::new(dir)
        .with_context(|| format!("설정 폴더를 감시하지 못했습니다: {}", dir.display()))?;
    let stop = Arc::new(Event::new().context("설정 감시를 시작하지 못했습니다")?);
    let thread_stop = Arc::clone(&stop);
    let mut current = fs::read(&path).ok();
    let thread = thread::Builder::new()
        .name("config-watch".into())
        .spawn(move || {
            let stop = thread_stop;
            while changes.wait(&stop, None) == Wake::Changed {
                if !changes.wait_until_quiet(&stop) {
                    return;
                }
                // Missing means deleted or about to be replaced; keep the old settings.
                let Some(result) = read_settled(&path, &changes, &stop) else {
                    continue;
                };
                match result {
                    Ok(bytes) => {
                        if current.as_ref() != Some(&bytes) {
                            current = Some(bytes.clone());
                            on_change(Config::from_bytes(&path, bytes));
                        }
                    }
                    Err(e) => on_change(Err(e).with_context(|| {
                        format!("설정 파일을 읽지 못했습니다: {}", path.display())
                    })),
                }
            }
        })
        .context("설정 감시를 시작하지 못했습니다")?;
    Ok(Watcher {
        stop,
        thread: Some(thread),
    })
}

/// Reads the file, retrying while it is locked. `None` if it is missing or on stop.
fn read_settled(
    path: &Path,
    changes: &FolderChanges,
    stop: &Event,
) -> Option<std::io::Result<Vec<u8>>> {
    let mut attempt = 1;
    loop {
        match fs::read(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return None,
            Err(_) if attempt < READ_ATTEMPTS => {
                attempt += 1;
                if changes.wait(stop, Some(DEBOUNCE)) == Wake::Stopped {
                    return None;
                }
            }
            result => return Some(result),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Changed,
    TimedOut,
    Stopped,
}

struct FolderChanges(HANDLE);

// SAFETY: change notification handles are not tied to a thread.
unsafe impl Send for FolderChanges {}

impl FolderChanges {
    fn new(dir: &Path) -> std::io::Result<Self> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let filter =
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        // SAFETY: `wide` is NUL-terminated.
        let handle = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, filter) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn wait(&self, stop: &Event, timeout: Option<Duration>) -> Wake {
        let handles = [stop.0, self.0];
        let timeout = timeout.map_or(INFINITE, |t| t.as_millis() as u32);
        // SAFETY: both handles are open for the lifetime of the borrowed values.
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout) } {
            WAIT_TIMEOUT => Wake::TimedOut,
            status if status == WAIT_OBJECT_0 + 1 => {
                // SAFETY: as above. This arms the handle for the next change.
                if unsafe { FindNextChangeNotification(self.0) } == 0 {
                    return Wake::Stopped;
                }
                Wake::Changed
            }
            _ => Wake::Stopped,
        }
    }

    /// Returns false when asked to stop.
    fn wait_until_quiet(&self, stop: &Event) -> bool {
        let deadline = Instant::now() + MAX_DEBOUNCE;
        loop {
            match self.wait(stop, Some(DEBOUNCE)) {
                Wake::Stopped => return false,
                Wake::TimedOut => return true,
                Wake::Changed if Instant::now() >= deadline => return true,
                Wake::Changed => {}
            }
        }
    }
}

impl Drop for FolderChanges {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value.
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

/// Written on first run. A test checks that it equals the built-in defaults.
const DEFAULT_CONFIG: &str = r##"# Tessel 설정 파일
# 저장하면 바로 적용됩니다. 지운 항목은 기본값으로 돌아갑니다.

# 창 모양과 단축키. "windows" 또는 "mac"
# mac 단축키는 Mac의 Command 자리에 있는 Alt를 씁니다. (Alt+T 새 탭, Alt+D 분할)
appearance = "windows"
shortcuts = "windows"

# 창의 닫기(X) 버튼. "quit" 또는 "background"
#   quit: 창과 그 안의 셸을 모두 끝냅니다. 실행 중인 명령이 있으면 먼저 묻습니다.
#   background: 창만 숨기고 셸은 계속 실행합니다. 아이콘이나 핫키로 다시 엽니다.
close_button = "quit"

# 색상 테마. 기본 제공:
#   어두운 테마: Tessel Dark, Catppuccin Mocha, Dracula, Gruvbox Dark, Nord,
#               One Dark, Solarized Dark, Tokyo Night
#   밝은 테마:   Tessel Light, Catppuccin Latte, One Light, Solarized Light
theme = "Tessel Dark"

# 새 탭에서 열 프로필의 이름
default_profile = "Windows PowerShell"

# 설치된 셸을 찾아 프로필로 추가합니다.
# (Windows PowerShell, 명령 프롬프트, PowerShell 7, WSL, Git Bash)
# false로 두면 아래 [[profiles]]에 적은 것만 씁니다.
detect_profiles = true

# 세션마다 보관할 줄 수 (100 ~ 200000)
scrollback = 10000

# 어디서나 Tessel 창을 불러오거나 숨기는 핫키. ""로 두면 쓰지 않습니다.
hotkey = "ctrl+`"

# 재부팅 뒤에도 이전 화면을 복원하도록 출력 내용을 디스크에 저장합니다.
# 화면에 나온 비밀번호나 토큰도 저장될 수 있으니, 원하지 않으면 false로 두세요.
persist_output = true

# 마우스로 선택하면 바로 복사합니다.
copy_on_select = false

# Tessel 창에서 Caps Lock을 짧게 누르면 한/영을 바꾸고, 길게 누르면 대문자를 고정합니다.
# 한국어 키보드에서만 동작합니다.
capslock_hangul = true

# Tessel 창에서 Win+C, Win+V로도 복사하고 붙여넣습니다. (Mac의 Command 키처럼)
win_copy_paste = true

# Shift+Enter를 누를 때. "auto", "newline", "enter"
#   auto: 프로그램이 지원하면 Shift+Enter를 그대로 알리고, 아니면 셸에서는 줄을 바꾸고
#         전체 화면 프로그램에서는 Enter로 보냅니다.
#   newline: 언제나 줄바꿈(Alt+Enter)을 보냅니다.  enter: 언제나 Enter와 같습니다.
shift_enter = "auto"

[font]
family = "Cascadia Mono"
size = 11.0        # 포인트 (6 ~ 72)
line_height = 1.0  # 줄 높이 배율 (0.8 ~ 2.0)

# 커서. 프로그램이 모양을 직접 정하면 그 모양을 따릅니다.
[cursor]
shape = "block"    # "block", "beam", "underline"
blink = false

[window]
padding = 0        # 글자 둘레의 추가 여백 (0 ~ 40)
opacity = 1.0      # 배경 불투명도 (0.3 ~ 1.0)

# 단축키: "키 조합" = "동작". "none"으로 두면 기본 단축키를 해제합니다.
# 조합 키는 ctrl, shift, alt, win이고, 특수 키는 up, down, left, right, home, end,
# pageup, pagedown, insert, delete, backspace, tab, enter, escape, space, f1 ~ f24,
# plus, minus, comma, period입니다.
#
# 동작 (기본 단축키):
#   탭
#     new_window (ctrl+shift+n)
#     new_tab (ctrl+shift+t, ctrl+n)      profile_menu (ctrl+shift+space)
#     duplicate_tab (ctrl+shift+d)        close_tab
#     next_tab (ctrl+tab)                 prev_tab (ctrl+shift+tab)
#     select_tab_1 ~ 8 (ctrl+alt+1 ~ 8)   last_tab (ctrl+alt+9)
#     move_tab_left (ctrl+alt+shift+left) move_tab_right (ctrl+alt+shift+right)
#     new_tab_profile_1 ~ 9 (ctrl+shift+1 ~ 9)
#   화면 분할
#     split_right (alt+shift+plus)        split_down (alt+shift+minus)
#     close_pane (ctrl+shift+w)           toggle_zoom (ctrl+shift+z)
#     next_pane, prev_pane
#     focus_left, focus_right, focus_up, focus_down (alt+방향키)
#     resize_left, resize_right, resize_up, resize_down (alt+shift+방향키)
#   편집과 검색
#     copy (ctrl+shift+c, ctrl+insert)    paste (ctrl+v, ctrl+shift+v, shift+insert)
#     copy_or_pass_through (ctrl+c): 선택 영역이 있으면 복사하고, 없으면 셸로 보냅니다.
#     select_all (ctrl+shift+a)           search (ctrl+shift+f)
#     search_next (ctrl+f3)               search_prev (ctrl+shift+f3)
#     clear_screen
#   명령 블록
#     prev_block (ctrl+alt+up)            next_block (ctrl+alt+down)
#     copy_block_output (ctrl+shift+o)    rerun_block (ctrl+shift+r)
#     toggle_fold (ctrl+shift+b)
#   스크롤
#     scroll_line_up (ctrl+shift+up)      scroll_line_down (ctrl+shift+down)
#     scroll_page_up (ctrl+shift+pageup)  scroll_page_down (ctrl+shift+pagedown)
#     scroll_top (ctrl+shift+home)        scroll_bottom (ctrl+shift+end)
#   창과 기타
#     command_palette (ctrl+shift+p)      settings (ctrl+comma)
#     font_increase (ctrl+plus)           font_decrease (ctrl+minus)
#     font_reset (ctrl+0)                 toggle_fullscreen (f11, alt+enter)
#     detach_window (ctrl+shift+q)        minimize
#     close_all_sessions                  quit
#     open_config                         open_sftp
[keys]
# "ctrl+v" = "none"
# "ctrl+shift+x" = "close_tab"

# 프로필을 추가합니다. 찾은 셸과 이름이 같으면 이 설정을 씁니다.
# cwd에는 ~ 와 %이름% 환경 변수를 쓸 수 있습니다.
#
# [[profiles]]
# name = "개발 서버"
# command = ["ssh.exe", "user@example.com"]
# cwd = "~"
# env = { LANG = "ko_KR.UTF-8" }

# 테마를 추가합니다. 빠진 색은 Tessel Dark를 따르고, 기본 테마와 이름이 같으면
# 적은 색만 바꿉니다. ansi는 검정부터 밝은 흰색까지 16가지 색입니다.
#
# [themes."내 테마"]
# fg = "#d8dee9"
# bg = "#14171f"
# cursor = "#7cc7ff"
# selection = "#2f4560"
# search = "#5c4a1e"
# search_active = "#b8791a"
# ansi = [
#   "#2a2f3a", "#f0717a", "#8fd18a", "#e8c26e", "#74aef6", "#c793ea", "#68cdd0", "#c5ccd9",
#   "#667085", "#ff8f96", "#a9e5a3", "#f7d78c", "#96c4ff", "#dbb0f7", "#8ae3e5", "#f4f6fa",
# ]
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{Action, Keymap, default_bindings};
    use std::sync::mpsc;

    fn shells() -> Vec<Profile> {
        detect_profiles_with(|_| None, |_| false, Vec::new())
    }

    fn parse(text: &str) -> anyhow::Result<Config> {
        Config::parse_with(text, shells)
    }

    fn error(text: &str) -> String {
        match parse(text) {
            Ok(_) => panic!("expected an error for {text:?}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn default_file_matches_the_defaults() {
        let config = parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(config, parse("").unwrap());
        assert_eq!(config.font.family, "Cascadia Mono");
        assert_eq!(config.font.size_pt, 11.0);
        assert_eq!(config.default_profile, "Windows PowerShell");
        assert_eq!(config.hotkey, "ctrl+`");
        Config::default();
    }

    #[test]
    fn one_setting_changes_and_the_rest_stays() {
        let set = |text, key, value| with_edits(text, &[Edit::set(key, value)]);
        let text = set(DEFAULT_CONFIG, "font.size", toml_edit::Value::from(14.0)).unwrap();
        let changed: Vec<_> = text
            .lines()
            .zip(DEFAULT_CONFIG.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
        assert!(changed[0].0.contains("14.0") && changed[0].0.contains('#'));
        // A missing setting goes above the first table.
        let text = set("[font]\nsize = 12\n", "close_button", "background".into());
        let config = parse(&text.unwrap()).unwrap();
        assert_eq!(config.close_button, CloseButton::Background);
        assert_eq!(config.font.size_pt, 12.0);
        // So does a missing table, wherever the file ends.
        let text = set(DEFAULT_CONFIG, "window.padding", 8.0.into()).unwrap();
        assert_eq!(parse(&text).unwrap().padding, 8.0);
        assert!(set("font = 3", "font.size", 9.0.into()).is_err());
    }

    #[test]
    fn themes_and_keys_are_edited_in_place() {
        let mut theme = builtin_theme("Nord").unwrap();
        theme.fg = [1, 2, 3];
        let name = "내 \"테마\". 1";
        let text = with_edits(DEFAULT_CONFIG, &theme_edits(name, &theme)).unwrap();
        assert!(parse(&text).unwrap().themes[name] == theme);
        let removed = with_edits(&text, &[Edit::at(["themes", name], None)]).unwrap();
        assert!(!parse(&removed).unwrap().themes.contains_key(name));

        let bind = Edit::at(["keys", "ctrl+shift+."], Some("search".into()));
        let text = with_edits(DEFAULT_CONFIG, &[bind]).unwrap();
        assert_eq!(parse(&text).unwrap().keys["ctrl+shift+."], "search");
        let unbind = Edit::at(["keys", "ctrl+shift+."], None);
        let text = with_edits(&text, &[unbind]).unwrap();
        assert!(parse(&text).unwrap().keys.is_empty());
    }

    #[test]
    fn shipped_settings_are_valid() {
        let config = parse(include_str!("../../../installer/config.toml")).unwrap();
        assert_eq!(config.appearance, Style::Mac);
        assert_eq!(config.warnings, Vec::<String>::new());
    }

    #[test]
    fn unknown_names_fall_back_and_keep_the_rest() {
        let text = "\nappearance = 'old'\nshortcuts = 'mac'\ntheme = 'Gone'\nscrollback = 500";
        let config = parse(text).unwrap();
        assert_eq!(config.appearance, Style::Windows);
        assert_eq!(config.shortcuts, Style::Mac);
        assert_eq!(config.theme, DEFAULT_THEME);
        assert_eq!(config.scrollback, 500);
        let [style, theme] = &config.warnings[..] else {
            panic!("{:?}", config.warnings);
        };
        assert!(style.contains("2번째 줄") && style.contains("old"));
        assert!(theme.contains("4번째 줄") && theme.contains("Gone"));
    }

    #[test]
    fn default_file_examples_are_valid() {
        // Uncomment everything from [keys] on that looks like TOML.
        let (_, tail) = DEFAULT_CONFIG.split_once("[keys]").unwrap();
        let mut text = String::from("[keys]");
        for line in tail.lines() {
            let code = line.strip_prefix("# ").unwrap_or(line);
            let is_code = code.starts_with(['[', '"', ']', ' '])
                || code.split_once(" = ").is_some_and(|(k, _)| k.is_ascii());
            text.push_str(if is_code { code } else { "" });
            text.push('\n');
        }
        let config = parse(&text).unwrap();
        assert!(config.profile("개발 서버").is_some());
        assert!(config.themes["내 테마"] == config.themes[DEFAULT_THEME]);
        assert_eq!(
            Keymap::new(config.shortcuts, &config.keys).1,
            Vec::<String>::new()
        );
    }

    #[test]
    fn default_file_documents_every_action_and_theme() {
        for action in Action::all() {
            let id = match action {
                Action::SelectTab(_) => "select_tab_1".to_owned(),
                Action::NewTabWithProfile(_) => "new_tab_profile_1".to_owned(),
                other => other.id(),
            };
            assert!(DEFAULT_CONFIG.contains(&id), "{id}");
        }
        for (name, ..) in BUILTIN_THEMES {
            assert!(DEFAULT_CONFIG.contains(name), "{name}");
        }
        assert!(default_bindings(Style::Mac).iter().all(|(chord, _)| {
            // The global hotkey would swallow the key before the window sees it.
            *chord != parse_chord("ctrl+`").unwrap()
        }));
    }

    #[test]
    fn partial_files_fall_back_to_defaults() {
        let config = parse("scrollback = 500\n[font]\nsize = 14").unwrap();
        assert_eq!(config.scrollback, 500);
        assert_eq!((config.font.size_pt, config.font.line_height), (14.0, 1.0));
        assert_eq!(config.theme, DEFAULT_THEME);
        assert!(config.persist_output);
    }

    #[test]
    fn errors_name_the_line() {
        for (text, line, part) in [
            ("\nscrollback = 5", 2, "scrollback"),
            ("[font]\nsize = 500", 2, "font.size"),
            ("[font]\nsize = nan", 2, "font.size"),
            ("[font]\nfamily = ' '", 2, "font.family"),
            ("shift_enter = 'x'", 1, "newline"),
            ("[cursor]\nshape = 'bar'", 2, "beam"),
            ("[window]\nopacity = 0.0", 2, "window.opacity"),
            ("[window]\n\npadding = 99", 3, "window.padding"),
            ("close_button = 'hide'", 1, "background"),
            ("\n\ndefault_profile = 'zsh'", 3, "zsh"),
            ("# 한글 주석\nhotkey = 'ctrl+nokey'", 2, "nokey"),
            ("colour = 1", 1, "colour"),
            ("scrollback = 'many'", 1, "형식"),
            ("theme = 'Nord'\nscrollback = = 3", 2, "문법"),
            ("[themes.a]\nfg = '#ffffff'\nbg = 'red'", 3, "red"),
            ("[[profiles]]\nname = 'a'\ncommand = []", 1, "command"),
            ("[[profiles]]\nname = 'a'", 1, "command"),
        ] {
            let message = error(text);
            assert!(
                message.contains(&format!("{line}번째 줄")),
                "{text:?}: {message}"
            );
            assert!(message.contains(part), "{text:?}: {message}");
        }
    }

    #[test]
    fn hex_colors() {
        assert_eq!(
            HexColor::parse("#1a2B3c"),
            Some(HexColor([0x1a, 0x2b, 0x3c]))
        );
        assert_eq!(HexColor::parse("#f0a"), Some(HexColor([0xff, 0x00, 0xaa])));
        for bad in ["", "#", "123456", "#12345", "#12345g", "#+12345", "#한"] {
            assert_eq!(HexColor::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn user_themes() {
        let config =
            parse("theme = 'Mine'\n[themes.Mine]\nbg = '#000'\n[themes.Nord]\nfg = '#fff'")
                .unwrap();
        let base = builtin_themes();
        assert_eq!(config.theme().bg, [0, 0, 0]);
        assert_eq!(config.theme().fg, base[DEFAULT_THEME].fg);
        assert_eq!(config.themes["Nord"].fg, [255; 3]);
        assert_eq!(config.themes["Nord"].bg, base["Nord"].bg);
        assert!(error("[themes.a]\nansi = ['#000']").contains("2번째 줄"));
    }

    #[test]
    fn builtin_themes_are_readable() {
        let luminance = |c: [u8; 3]| {
            let [r, g, b] = c.map(|v| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let contrast = |a, b| {
            let (a, b) = (luminance(a), luminance(b));
            (f64::max(a, b) + 0.05) / (f64::min(a, b) + 0.05)
        };
        let themes = builtin_themes();
        assert_eq!(themes.len(), BUILTIN_THEMES.len());
        let light = themes.values().filter(|t| luminance(t.bg) > 0.5).count();
        assert!(light >= 3 && themes.len() - light >= 3);
        for (name, theme) in &themes {
            assert!(contrast(theme.fg, theme.bg) >= 4.5, "{name}");
            for highlight in [theme.selection, theme.search, theme.search_active] {
                assert_ne!(highlight, theme.bg, "{name}");
                assert!(contrast(theme.fg, highlight) >= 2.5, "{name} {highlight:?}");
            }
        }
    }

    #[test]
    fn user_profiles_extend_and_override_detected_ones() {
        let text = "[[profiles]]\nname = 'Windows PowerShell'\ncommand = ['x.exe', '-a']\n\
                    env = { A = '1' }\n[[profiles]]\nname = 'ssh'\ncommand = ['ssh']";
        let config = parse(text).unwrap();
        let names: Vec<_> = config.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Windows PowerShell", "ssh", "명령 프롬프트"]);
        assert_eq!(config.profiles[0].argv, ["x.exe", "-a"]);
        assert_eq!(config.profiles[0].env["A"], "1");

        let only = parse("detect_profiles = false\n[[profiles]]\nname='ssh'\ncommand=['ssh']");
        assert_eq!(only.unwrap().default_profile, "ssh");
        assert!(error("detect_profiles = false").contains("프로필"));
        let twice = "[[profiles]]\nname='a'\ncommand=['a']\n[[profiles]]\nname='a'\ncommand=['b']";
        assert!(error(twice).contains("4번째 줄"));
    }

    #[test]
    fn profile_paths_expand() {
        let var = |name: &str| match name {
            "USERPROFILE" => Some("C:\\Users\\me".to_owned()),
            "ROOT" => Some("D:\\src".to_owned()),
            _ => None,
        };
        assert_eq!(expand_path("~", var), "C:\\Users\\me");
        assert_eq!(expand_path("~\\dev", var), "C:\\Users\\me\\dev");
        assert_eq!(expand_path("%ROOT%\\a", var), "D:\\src\\a");
        assert_eq!(expand_path("~x\\%NO%\\100%", var), "~x\\%NO%\\100%");
    }

    #[test]
    fn detects_optional_shells() {
        let env = |name: &str| {
            Some(OsString::from(match name {
                "SystemRoot" => "C:\\Windows",
                "ProgramFiles" => "C:\\PF",
                "PATH" => "C:\\Windows\\System32;D:\\Tools\\Git\\cmd;D:\\ps",
                _ => return None,
            }))
        };
        let files = [
            "C:\\Windows\\System32\\wsl.exe",
            "C:\\Windows\\System32\\bash.exe",
            "D:\\Tools\\Git\\cmd\\git.exe",
            "D:\\Tools\\Git\\bin\\bash.exe",
            "D:\\ps\\pwsh.exe",
        ];
        let exists = |path: &Path| files.iter().any(|f| Path::new(f) == path);
        let profiles = detect_profiles_with(env, exists, vec!["Ubuntu".into()]);
        let shown: Vec<_> = profiles
            .iter()
            .map(|p| (p.name.as_str(), p.argv.join(" ")))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "Windows PowerShell",
                    "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe -NoLogo".into()
                ),
                ("명령 프롬프트", "C:\\Windows\\System32\\cmd.exe".to_owned()),
                ("PowerShell", "D:\\ps\\pwsh.exe -NoLogo".into()),
                (
                    "WSL: Ubuntu",
                    "C:\\Windows\\System32\\wsl.exe -d Ubuntu".into()
                ),
                (
                    "Git Bash",
                    "D:\\Tools\\Git\\bin\\bash.exe --login -i".into()
                ),
            ]
        );
        assert_eq!(shells().len(), 2);
    }

    #[test]
    fn detected_shells_on_this_pc_exist() {
        for profile in detect_profiles() {
            assert!(
                fs::symlink_metadata(&profile.argv[0]).is_ok(),
                "{profile:?}"
            );
        }
    }

    // The only test that touches the environment, and nothing else here reads this variable.
    #[test]
    fn first_run_writes_the_default_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new folder").join("config.toml");
        // SAFETY: Windows environment access is thread-safe.
        unsafe { std::env::set_var("TESSEL_CONFIG", &path) };
        let config = Config::load().unwrap();
        assert_eq!(config.theme, DEFAULT_THEME);
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);

        fs::write(&path, "\u{feff}theme = 'Nord'").unwrap();
        assert_eq!(Config::load().unwrap().theme, "Nord");
        fs::write(&path, b"theme = '\xff'").unwrap();
        assert!(Config::load().err().unwrap().to_string().contains("UTF-8"));
        // SAFETY: as above.
        unsafe { std::env::remove_var("TESSEL_CONFIG") };
    }

    #[test]
    fn watching_survives_rename_saves_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "theme = 'Nord'").unwrap();
        let (tx, rx) = mpsc::channel();
        let watcher = watch_path(path.clone(), move |result| {
            tx.send(result.map(|c| c.theme).map_err(|e| e.to_string()))
                .unwrap();
        })
        .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let quiet = || rx.recv_timeout(Duration::from_millis(600)).is_err();

        // Several quick writes arrive as one change.
        for theme in ["Dracula", "One Dark", "One Light"] {
            fs::write(&path, format!("theme = '{theme}'")).unwrap();
        }
        assert_eq!(next().unwrap(), "One Light");
        assert!(quiet());

        // Editors rename a temporary file into place, some after deleting the old one.
        for theme in ["Dracula", "Nord"] {
            let temp = dir.path().join("config.toml.tmp");
            fs::write(&temp, format!("theme = '{theme}'")).unwrap();
            if theme == "Dracula" {
                fs::remove_file(&path).unwrap();
                thread::sleep(DEBOUNCE * 2);
            }
            fs::rename(&temp, &path).unwrap();
            assert_eq!(next().unwrap(), theme);
        }

        fs::write(&path, "\nscrollback = 1").unwrap();
        assert!(next().unwrap_err().contains("2번째 줄"));

        // Unrelated files and unchanged content are ignored.
        fs::write(dir.path().join("other.txt"), "x").unwrap();
        fs::write(&path, "\nscrollback = 1").unwrap();
        assert!(quiet());

        drop(watcher);
        fs::write(&path, "theme = 'Nord'").unwrap();
        assert!(quiet());
    }
}
