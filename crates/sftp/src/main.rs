//! Tessel SFTP: copies files to and from servers, in a program of its own so that transfers
//! go on when the terminal is closed.
#![windows_subsystem = "windows"]

mod askpass;
mod client;
mod names;
mod pane;
mod platform;
mod ssh;
mod transfer;
mod ui;

use std::sync::Arc;

use egui::{IconData, ViewportBuilder};
use tessel_app::config::Config;
use tessel_app::look;

fn main() {
    // SSH starts this program too, with the question as its only argument.
    let asked = std::env::var(ssh::ASKPASS_VAR);
    let result = match (asked, std::env::args().nth(1)) {
        (Ok(host), Some(question)) => askpass::run(&host, question),
        _ => {
            let viewport = ViewportBuilder::default()
                .with_title("Tessel SFTP")
                .with_inner_size([1080.0, 680.0])
                .with_min_inner_size([640.0, 400.0])
                .with_drag_and_drop(true);
            // From the terminal: the server that it is logged in to.
            let login = std::env::args().nth(1);
            let login = login.and_then(|text| serde_json::from_str(&text).ok());
            open(viewport, |cc| {
                let mut app = ui::App::new(&cc.egui_ctx);
                if let Some(login) = login {
                    app.start_with(login);
                }
                Box::new(app)
            })
        }
    };
    if let Err(error) = result {
        platform::error_box(&format!("창을 열지 못했습니다.\n\n{error}"));
        std::process::exit(1);
    }
}

/// Opens a window that looks like the terminal.
fn open(
    viewport: ViewportBuilder,
    app: impl FnOnce(&eframe::CreationContext<'_>) -> Box<dyn eframe::App>,
) -> eframe::Result {
    let mut options = eframe::NativeOptions {
        viewport: viewport.with_icon(icon()),
        renderer: eframe::Renderer::Wgpu,
        centered: true,
        ..Default::default()
    };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN;
        setup.power_preference = wgpu::PowerPreference::LowPower;
    }
    eframe::run_native(
        "Tessel SFTP",
        options,
        Box::new(|cc| {
            look::install_fonts(&cc.egui_ctx);
            // An error in the settings is the terminal's to report.
            let config = Config::load().unwrap_or_default();
            look::apply_theme(&cc.egui_ctx, &config.theme());
            if let Some(window) = cc.winit_window() {
                look::apply_title_bar(window, &config.theme());
            }
            Ok(app(cc))
        }),
    )
}

/// The largest picture in the icon file, which is a PNG.
fn icon() -> Arc<IconData> {
    let file = include_bytes!("../../../assets/tessel.ico");
    let start = file.windows(4).rposition(|bytes| bytes == b"\x89PNG");
    let picture = start.and_then(|at| eframe::icon_data::from_png_bytes(&file[at..]).ok());
    Arc::new(picture.unwrap_or_default())
}
