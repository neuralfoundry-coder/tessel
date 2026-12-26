#![windows_subsystem = "windows"]

mod app;
mod chrome;
mod gfx;
mod keys;
mod platform;
mod settings;
mod windows;

use winit::event_loop::{DeviceEvents, EventLoop};

fn main() {
    if let Err(error) = run() {
        platform::error_box(&format!("{error:#}"));
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let requested = match (args.next().as_deref(), args.next()) {
        (Some("--window"), Some(number)) => number.parse().ok(),
        _ => None,
    };
    let Some(number) = requested.map_or_else(choose_window, |n| Ok(Some(n)))? else {
        return Ok(());
    };
    let event_loop = EventLoop::<app::UserEvent>::with_user_event().build()?;
    // Windows does not call a keyboard hook, see `keys.rs`, while a window of a process that
    // also receives raw input has the focus. Nothing here needs raw input.
    event_loop.listen_device_events(DeviceEvents::Never);
    let proxy = event_loop.create_proxy();
    let show = proxy.clone();
    let Some(slot) = windows::Slot::take(number, move || {
        let _ = show.send_event(app::UserEvent::Show);
    })?
    else {
        return Ok(());
    };
    let mut app = app::App::new(proxy, slot);
    event_loop.run_app(&mut app)?;
    Ok(())
}

/// What a plain start opens: the windows left from last time, or else a new one.
/// `None` if showing a hidden window was enough.
fn choose_window() -> anyhow::Result<Option<u32>> {
    let (running, waiting): (Vec<u32>, Vec<u32>) = windows::all()
        .into_iter()
        .partition(|n| windows::is_running(*n));
    if let Some(hidden) = running.iter().find(|n| windows::is_hidden(**n)) {
        windows::show(*hidden);
        return Ok(None);
    }
    let Some((first, rest)) = waiting.split_first() else {
        return windows::reserve(&windows::Saved::default()).map(Some);
    };
    if running.is_empty() {
        for number in rest {
            windows::start(*number)?;
        }
    }
    Ok(Some(*first))
}
