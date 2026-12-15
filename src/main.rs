//! Desktop build of the same app — handy for testing before installing on the phone.

#[cfg(not(target_os = "android"))]
fn main() -> eframe::Result {
    env_logger::init();
    let data_dir = dirs::config_dir().unwrap_or_else(|| ".".into()).join("polestar-dash");
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([420.0, std::env::var("PD_H").ok().and_then(|v| v.parse().ok()).unwrap_or(860.0)]),
        ..Default::default()
    };
    eframe::run_native(
        "Polestar Dash",
        options,
        Box::new(move |cc| Ok(Box::new(polestar_dash::DashApp::new(cc, data_dir, 14.0)))),
    )
}

#[cfg(target_os = "android")]
fn main() {}
