//! Tessel's windows. Each one is a process of its own, and all share one session host.
//!
//! A numbered file per window says which sessions it shows. The file goes away when the
//! window is closed for good, so files without a running window are to be reopened.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::PathBuf;
use std::ptr::null;

use anyhow::{Context, Result, bail};
use protocol::{SessionId, SessionInfo};
use serde::{Deserialize, Serialize};
use tessel_app::layout::PaneTree;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, POINT, RECT, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, ResetEvent,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GA_ROOT, GetAncestor, GetPropW, GetWindowRect, SetPropW,
    WindowFromPoint,
};

use crate::platform::wide;

const ASFW_ANY: u32 = u32::MAX;
/// Height of the part of a window that accepts dropped tabs, in points.
const DROP_ZONE: f32 = 80.0;

#[derive(Serialize, Deserialize)]
pub struct Tab {
    pub tree: PaneTree,
    pub focus: SessionId,
    #[serde(default)]
    pub zoomed: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub placement: Option<Placement>,
    pub tabs: Vec<Tab>,
    pub active: usize,
}

/// A tab on its way to a window that is already running.
#[derive(Serialize, Deserialize)]
pub struct Dropped {
    pub tab: Tab,
    pub sessions: Vec<SessionInfo>,
}

fn folder() -> Result<PathBuf> {
    let dir = protocol::state_dir()?.join("windows");
    std::fs::create_dir_all(&dir).with_context(|| {
        format!(
            "창 정보를 저장할 폴더를 만들지 못했습니다: {}",
            dir.display()
        )
    })?;
    Ok(dir)
}

fn file(number: u32) -> Result<PathBuf> {
    Ok(folder()?.join(format!("{number}.json")))
}

pub fn load(number: u32) -> Option<Saved> {
    let text = std::fs::read_to_string(file(number).ok()?).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save(number: u32, saved: &Saved) -> Result<()> {
    let path = file(number)?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, serde_json::to_string(saved)?)?;
    std::fs::rename(&temp, &path)?;
    Ok(())
}

pub fn remove(number: u32) {
    if let Ok(path) = file(number) {
        let _ = std::fs::remove_file(path);
    }
}

/// Numbers of all windows that have a file, in order.
pub fn all() -> Vec<u32> {
    let Some(entries) = folder().ok().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let mut numbers: Vec<u32> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json")?.parse().ok())
        .collect();
    numbers.sort_unstable();
    numbers
}

/// Sessions that belong to windows other than this one, running or not.
pub fn claimed_by_others(number: u32) -> HashSet<SessionId> {
    all()
        .into_iter()
        .filter(|n| *n != number)
        .filter_map(load)
        .flat_map(|saved| saved.tabs)
        .flat_map(|tab| tab.tree.sessions())
        .collect()
}

pub fn others_running(number: u32) -> bool {
    all().into_iter().any(|n| n != number && is_running(n))
}

/// Reserves a number for a new window by creating its file.
pub fn reserve(saved: &Saved) -> Result<u32> {
    for number in 0..1000 {
        if is_running(number) {
            continue;
        }
        // Creating the file is atomic, so two windows never get the same number.
        match std::fs::File::create_new(file(number)?) {
            Ok(mut file) => {
                file.write_all(serde_json::to_string(saved)?.as_bytes())?;
                return Ok(number);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).context("창 정보를 저장하지 못했습니다"),
        }
    }
    bail!("창이 너무 많습니다")
}

/// Starts the process of a window whose file exists.
pub fn start(number: u32) -> Result<()> {
    std::process::Command::new(std::env::current_exe()?)
        .args(["--window", &number.to_string()])
        .spawn()
        .context("새 창을 열지 못했습니다")?;
    Ok(())
}

/// Reserves and starts a window, leaving nothing behind if that fails.
pub fn open(saved: &Saved) -> Result<()> {
    let number = reserve(saved)?;
    start(number).inspect_err(|_| remove(number))
}

/// Unique per user and per test environment, to keep isolated runs apart.
fn scope() -> Result<String> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    protocol::pipe_name()?.hash(&mut hasher);
    Ok(format!("{:016x}", hasher.finish()))
}

fn event_name(kind: &str, number: u32) -> Result<Vec<u16>> {
    Ok(wide(&format!("Local\\Tessel{kind}-{}-{number}", scope()?)))
}

/// Runs `f` with an existing event, if there is one.
fn with_event<T>(kind: &str, number: u32, f: impl FnOnce(HANDLE) -> T) -> Option<T> {
    let name = event_name(kind, number).ok()?;
    let access = EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE;
    // SAFETY: the name is NUL-terminated, and the handle is closed exactly once.
    unsafe {
        let event = OpenEventW(access, 0, name.as_ptr());
        if event.is_null() {
            return None;
        }
        let result = f(event);
        CloseHandle(event);
        Some(result)
    }
}

pub fn is_running(number: u32) -> bool {
    with_event("Show", number, |_| ()).is_some()
}

/// Whether a running window is out of sight, waiting for its hotkey.
pub fn is_hidden(number: u32) -> bool {
    // SAFETY: the handle is valid during the call.
    with_event("Hidden", number, |event| unsafe {
        WaitForSingleObject(event, 0) == WAIT_OBJECT_0
    })
    .unwrap_or(false)
}

/// Brings a running window forward; it also picks up tabs dropped on it.
pub fn show(number: u32) {
    with_event("Show", number, |event| {
        // SAFETY: the handle is valid during the call.
        unsafe {
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event);
        }
    });
}

/// Marks this process as the window with a number, until dropped.
pub struct Slot {
    pub number: u32,
    show: HANDLE,
    hidden: HANDLE,
}

impl Slot {
    /// `None` if that window is already running. `on_show` runs on a thread of its own.
    pub fn take(number: u32, on_show: impl Fn() + Send + 'static) -> Result<Option<Slot>> {
        let (show_name, hidden_name) = (event_name("Show", number)?, event_name("Hidden", number)?);
        // SAFETY: the names are NUL-terminated and default security is requested.
        let (show, existed) = unsafe {
            let event = CreateEventW(null(), 0, 0, show_name.as_ptr());
            (event, GetLastError() == ERROR_ALREADY_EXISTS)
        };
        if show.is_null() {
            bail!("다른 Tessel 창과의 통신을 준비하지 못했습니다.");
        }
        if existed {
            // SAFETY: `show` is open and not used again.
            unsafe { CloseHandle(show) };
            return Ok(None);
        }
        // SAFETY: as above. Stays set until reset. A null handle only makes later calls fail.
        let hidden = unsafe { CreateEventW(null(), 1, 0, hidden_name.as_ptr()) };
        let raw = show as usize;
        std::thread::spawn(move || {
            // SAFETY: the handle stays open until the process is about to exit; after it
            // is closed the wait fails and the loop ends.
            while unsafe { WaitForSingleObject(raw as HANDLE, INFINITE) } == WAIT_OBJECT_0 {
                on_show();
            }
        });
        Ok(Some(Slot {
            number,
            show,
            hidden,
        }))
    }

    pub fn set_hidden(&self, hidden: bool) {
        // SAFETY: the handle is owned by this value.
        unsafe {
            if hidden {
                SetEvent(self.hidden);
            } else {
                ResetEvent(self.hidden);
            }
        }
    }

    /// Lets other windows recognize this one under the mouse.
    pub fn label(&self, window: HWND) {
        if let Ok(name) = scope() {
            let name = wide(&format!("Tessel-{name}"));
            // SAFETY: the name is NUL-terminated. The value is a number, not a pointer.
            unsafe { SetPropW(window, name.as_ptr(), (self.number as usize + 1) as HANDLE) };
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // SAFETY: both handles are owned by this value.
        unsafe {
            CloseHandle(self.show);
            CloseHandle(self.hidden);
        }
    }
}

/// The Tessel window whose top part is at a screen position.
pub fn drop_target(x: i32, y: i32) -> Option<u32> {
    let name = wide(&format!("Tessel-{}", scope().ok()?));
    // SAFETY: the name is NUL-terminated, `rect` is a valid out pointer, and every call
    // copes with a window that has just gone away.
    unsafe {
        let window = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
        if window.is_null() {
            return None;
        }
        let number = (GetPropW(window, name.as_ptr()) as usize).checked_sub(1)?;
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(window, &mut rect) == 0 {
            return None;
        }
        let zone = DROP_ZONE * GetDpiForWindow(window) as f32 / 96.0;
        ((y - rect.top) as f32 <= zone).then_some(number as u32)
    }
}

/// Hands a tab to a running window.
pub fn send_tab(number: u32, dropped: &Dropped) -> Result<()> {
    let name = format!("{number}-{}-{}.drop", std::process::id(), dropped.tab.focus);
    let path = folder()?.join(name);
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, serde_json::to_string(dropped)?)?;
    std::fs::rename(&temp, &path)?;
    show(number);
    Ok(())
}

/// Tabs that other windows have handed to this one.
pub fn receive_tabs(number: u32) -> Vec<Dropped> {
    let Some(entries) = folder().ok().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let prefix = format!("{number}-");
    let mut tabs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.ends_with(".drop") {
            let text = std::fs::read_to_string(entry.path());
            // Removed even when unreadable, or it would be tried again forever.
            let _ = std::fs::remove_file(entry.path());
            tabs.extend(text.ok().and_then(|t| serde_json::from_str(&t).ok()));
        }
    }
    tabs
}
