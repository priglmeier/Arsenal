//! Arsenal - Arma Reforger Server Launcher.
//!
//! Run without arguments for the GUI. `arsenal --help` lists the small CLI.

// Release builds on Windows are GUI programs, so no terminal window opens behind the app.
// Debug builds keep the console, which is useful for seeing panics while developing.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod build_info;
mod cli;
mod config;
mod launch;
mod logfiles;
mod logfilter;
mod metrics;
mod panels;
mod paths;
mod server;
mod share;
mod settings;
mod state;
mod theme;
mod workshop;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = cli::run(&args) {
        std::process::exit(code);
    }

    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Arsenal")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    // Windows: draw with Direct3D 12 instead of OpenGL. The NVIDIA OpenGL driver 610.88
    // (nvoglv64.dll) ends the program. Linux keeps OpenGL.
    #[cfg(windows)]
    {
        options.renderer = eframe::Renderer::Wgpu;
        options.wgpu_options.supported_backends = eframe::wgpu::Backends::DX12;
    }

    let result = eframe::run_native(
        "Arsenal",
        options,
        Box::new(|cc| Box::new(app::ArsenalApp::new(cc))),
    );
    // Release builds on Windows have no console, so show why Arsenal could not start.
    if let Err(err) = &result {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("Arsenal could not start")
            .set_description(err.to_string())
            .show();
    }
    result
}
