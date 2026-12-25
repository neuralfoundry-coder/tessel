#![windows_subsystem = "windows"]

mod app;
mod chrome;
mod gfx;
mod platform;

use winit::event_loop::EventLoop;

fn main() {
    if let Err(error) = run() {
        platform::error_box(&format!("{error:#}"));
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let event_loop = EventLoop::<app::UserEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let show = proxy.clone();
    // A second launch brings the running window forward instead of opening another
    // UI, because two UIs would overwrite each other's saved layout.
    let Some(_instance) = platform::single_instance(move || {
        let _ = show.send_event(app::UserEvent::Show);
    })?
    else {
        return Ok(());
    };
    let mut app = app::App::new(proxy);
    event_loop.run_app(&mut app)?;
    Ok(())
}
