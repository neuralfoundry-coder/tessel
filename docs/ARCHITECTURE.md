# Tessel architecture and crate contracts

A GPU terminal for Windows. `app.exe` (UI) talks over a named pipe to `host.exe`,
which owns the ConPTY shells, so shells survive the UI closing or crashing.

The host runs an authoritative `term_core::Terminal` per session. The UI runs its own
copy, built from a snapshot and then the same ordered stream of output and resizes.
Only the host sends `Event::PtyWrite` replies to the shell; the UI ignores them.

Shared types are in `crates/term-core/src/types.rs` and
`crates/protocol/src/messages.rs`. Changing either needs agreement from every owner.

`tessel-sftp.exe` (`crates/sftp`) is a separate program that needs neither of them.

## term-core

```rust
impl Terminal {
    pub fn new(size: Size, scrollback: usize) -> Self;
    pub fn advance(&mut self, bytes: &[u8]) -> Vec<Event>;
    pub fn resize(&mut self, size: Size);
    pub fn size(&self) -> Size;
    pub fn modes(&self) -> Modes;
    pub fn frame(&self) -> Frame;
    pub fn scroll(&mut self, scroll: Scroll);

    /// `right_half`: the pointer is in the right half of the cell.
    pub fn selection_start(&mut self, kind: SelectionKind, at: ViewPoint, right_half: bool);
    pub fn selection_update(&mut self, at: ViewPoint, right_half: bool);
    pub fn selection_clear(&mut self);
    pub fn select_all(&mut self);
    pub fn selection_text(&self) -> Option<String>;
    pub fn hyperlink_at(&self, at: ViewPoint) -> Option<String>;

    /// Literal search over the screen and scrollback. Returns the match count and
    /// activates the match nearest the bottom. An empty query clears the search.
    pub fn search(&mut self, query: &str, case_sensitive: bool) -> usize;
    /// Moves to the next or previous match, scrolls to it, returns its index.
    pub fn search_step(&mut self, forward: bool) -> Option<usize>;

    pub fn blocks(&self) -> Vec<Block>;
    pub fn block_at(&self, row: u16) -> Option<u64>;
    pub fn block_output(&self, id: u64) -> Option<String>;
    pub fn scroll_to_block(&mut self, id: u64) -> bool;
    /// Hides the output rows of a finished block in `frame()`.
    pub fn toggle_fold(&mut self, id: u64) -> bool;

    /// The cursor that programs get unless they choose one themselves.
    pub fn set_default_cursor(&mut self, shape: CursorShape, blinking: bool);

    /// VT bytes that recreate screen, scrollback, modes, cursor, and blocks (with
    /// ids and times) in a fresh `Terminal` of the same size.
    pub fn snapshot(&self) -> Vec<u8>;
}
```

Blocks come from OSC 133 `A`, `B`, `C`, `D;<exit>`; the cwd from OSC 7 and OSC 9;9.
The command line comes from OSC 633 `E;<escaped>` (VS Code escaping: `\\`, `\xHH`).
Marks must survive reflow on resize and scrollback trimming.

Of the kitty keyboard protocol only "disambiguate escape codes" is supported, and queries
are answered accordingly. The stacks of both screens are part of the snapshot. A new shell
prompt resets them, in case a program died without doing so.

## protocol

```rust
pub struct Client; // Clone + Send
impl Client {
    /// Connects, starting `host_exe` detached if no host is listening, and performs
    /// the Hello exchange. `on_msg` runs on a reader thread.
    pub fn connect_or_spawn(host_exe: &Path, on_msg: impl Fn(HostMsg) + Send + 'static)
        -> anyhow::Result<Client>;
    pub fn send(&self, msg: ClientMsg) -> anyhow::Result<()>; // must not block the UI
}
```

The pipe name includes the user SID and is overridable with `TESSEL_PIPE` for tests.
The pipe ACL grants the current user only and rejects remote clients. State lives in
`%LOCALAPPDATA%\tessel`, overridable with `TESSEL_STATE_DIR`.

## render

```rust
pub struct Theme { pub fg: [u8;3], pub bg: [u8;3], pub cursor: [u8;3], pub selection: [u8;3],
    pub search: [u8;3], pub search_active: [u8;3], pub ansi: [[u8;3];16] } // Clone, Debug, PartialEq
pub struct FontConfig { pub family: String, pub size_pt: f32, pub line_height: f32 }
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 } // physical pixels
pub struct PaneView<'a> { pub rect: Rect, pub frame: &'a Frame, pub theme: &'a Theme,
    pub focused: bool, pub cursor_on: bool, pub preedit: Option<&'a str>,
    pub transparent: bool /* the caller paints the background */ }
impl Renderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat,
        font: &FontConfig, scale: f32) -> anyhow::Result<Self>;
    pub fn set_font(&mut self, font: &FontConfig, scale: f32);
    pub fn cell_size(&self) -> (f32, f32); // whole physical pixels
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue,
        viewport: (u32, u32), panes: &[PaneView]);
    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>);
}
```

Grid origin is the pane rect's top left. Row marks are drawn by the app, not here.

## app support modules (`crates/app/src`)

Pure logic, no window: `config.rs`, `keymap.rs`, `input.rs`, `layout.rs`, `palette.rs`.
Win32: `hotkey.rs`. The window, `main.rs`, and wiring belong to the integrator.

```rust
// config.rs: %APPDATA%\tessel\config.toml, overridable with TESSEL_CONFIG
pub struct Config { pub font: FontConfig, pub theme: String, pub themes: BTreeMap<String, Theme>,
    pub default_profile: String, pub profiles: Vec<Profile>, pub scrollback: u32,
    pub hotkey: String, pub persist_output: bool, pub copy_on_select: bool, pub keys: BTreeMap<String, String> }
pub struct Profile { pub name: String, pub argv: Vec<String>, pub cwd: Option<String>, pub env: BTreeMap<String,String> }
impl Config { pub fn load() -> anyhow::Result<Self>; pub fn theme(&self) -> render::Theme; }
pub fn watch(on_change: impl Fn(anyhow::Result<Config>) + Send + 'static) -> anyhow::Result<Watcher>;

// keymap.rs
pub enum Action { /* every user-visible command, with `id()` and Korean `label()` */ }
impl Keymap { pub fn new(overrides: &BTreeMap<String,String>) -> (Self, Vec<String> /* problems */);
    pub fn lookup(&self, key: &winit::keyboard::Key, mods: ModifiersState) -> Option<Action>;
    pub fn shortcut(&self, action: Action) -> Option<String>; }

// input.rs
pub fn encode_key(event: &KeyInput, mods: ModifiersState, modes: &Modes) -> Option<Vec<u8>>;
pub fn encode_mouse(ev: MouseInput, at: ViewPoint, mods: ModifiersState, modes: &Modes) -> Option<Vec<u8>>;
pub fn encode_paste(text: &str, modes: &Modes) -> Vec<u8>; // strips embedded paste terminators
pub fn paste_needs_confirm(text: &str) -> bool;

// layout.rs: binary split tree, serde-serializable, leaves hold a session id
impl PaneTree { split, close, focus_direction, resize_split, rects(area, gap) -> Vec<(SessionId, Rect)>, dividers }

// palette.rs
pub fn filter<'a>(query: &str, items: &'a [PaletteItem]) -> Vec<&'a PaletteItem>; // fuzzy, Korean-aware (choseong)

// hotkey.rs
pub fn register(spec: &str, on_press: impl Fn() + Send + 'static) -> anyhow::Result<HotkeyGuard>; // error on conflict
```

Settings (`settings/`) are previewed in memory while a control is being used and written
with `config::update` when it is let go. The file watcher then tells the other windows.
Unknown values in the file are listed in `Config::warnings` and replaced by the default.

## sftp

`ssh.rs` starts the SSH program of Windows or WSL without a window, and `client.rs` speaks
SFTP version 3 over its standard input and output. SSH asks for passwords and host keys by
starting `tessel-sftp.exe` again as `SSH_ASKPASS` (`askpass.rs`); nothing is accepted or
stored on the user's behalf. `transfer.rs` writes to `<name>.part` and renames at the end.
The terminal passes the server that the focused pane is logged in to as a JSON argument. It is
read from the command line of the running block (`app/src/ssh.rs`), which a program can forge,
so only options that cannot run anything are taken over.
Names from the server are checked in `names.rs` before they are used on this PC.

## Windows

Each window is its own `tessel.exe` process; all of them share one session host
(`crates/app/src/windows.rs`). `<state>/windows/<n>.json` holds the tabs and position of
window `n`, and named events tell whether it is running or hidden. A plain start reopens
files without a running window, or else opens a new one. Moving a tab only changes which
file lists its sessions, so its shells never notice.
