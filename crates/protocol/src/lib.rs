//! Messages, framing, the named pipe, and the client library shared by the UI
//! and the session host.

mod client;
pub mod frame;
mod messages;
pub mod pipe;
pub mod vars;
mod win;

pub use client::Client;
pub use messages::*;
pub use win::{current_user_sid, is_elevated, spawn_detached};

use std::path::PathBuf;

/// The full pipe path. `TESSEL_PIPE` may hold a bare name or a full path.
///
/// Elevated processes use a separate pipe, so that an ordinary process can never
/// type into an administrator's shell.
pub fn pipe_name() -> anyhow::Result<String> {
    if let Some(name) = std::env::var("TESSEL_PIPE").ok().filter(|n| !n.is_empty()) {
        return Ok(if name.starts_with(r"\\") {
            name
        } else {
            format!(r"\\.\pipe\{name}")
        });
    }
    let suffix = if is_elevated()? { "-elevated" } else { "" };
    Ok(format!(r"\\.\pipe\tessel-{}{suffix}", current_user_sid()?))
}

/// Where the host keeps its state. `TESSEL_STATE_DIR` overrides it exactly.
pub fn state_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("TESSEL_STATE_DIR").filter(|d| !d.is_empty()) {
        return Ok(dir.into());
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set"))?;
    let mut dir = PathBuf::from(base).join("tessel");
    if is_elevated()? {
        dir.push("elevated");
    }
    Ok(dir)
}
