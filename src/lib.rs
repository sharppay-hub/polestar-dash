pub mod api;
pub mod app;
pub mod history;
pub mod worker;

pub use app::DashApp;

/// Android entry point (NativeActivity -> libpolestar_dash.so).
#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(android: winit::platform::android::activity::AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info));

    let data_dir = android
        .internal_data_path()
        .unwrap_or_else(|| std::path::PathBuf::from("/data/local/tmp/polestar-dash"));

    let options = eframe::NativeOptions { android_app: Some(android.clone()), ..Default::default() };
    let res = eframe::run_native(
        "Polestar Dash",
        options,
        Box::new(move |cc| {
            // egui draws edge to edge; leave room for the status bar.
            Ok(Box::new(DashApp::new(cc, data_dir, 36.0).with_android(android)))
        }),
    );
    if let Err(e) = res {
        log::error!("eframe failed: {e}");
    }
}
