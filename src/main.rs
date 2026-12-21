#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod capture;
mod client;
mod discovery;
mod encoder;
mod netif;
mod protocol;
mod room;
mod scene;
mod selftest;
mod theme;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|a| a == "--selftest").unwrap_or(false) {
        if let Err(e) = selftest::run(&args[2..]) {
            eprintln!("selftest failed: {e:#}");
            // CI: surface the reason as a GitHub annotation. Windows GUI builds
            // have no stdout, so also leave it in a file the workflow prints.
            println!("::error title=selftest::{e:#}");
            let _ = std::fs::write("selftest-error.txt", format!("{e:#}"));
            std::process::exit(1);
        }
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ShareScreen")
            .with_inner_size([1040.0, 700.0])
            .with_min_inner_size([860.0, 580.0])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).unwrap_or_default()),
        ..Default::default()
    };
    eframe::run_native("ShareScreen", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
