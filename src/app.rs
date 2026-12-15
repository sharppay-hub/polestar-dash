//! The dashboard UI (egui). Runs identically on Android and desktop.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Vec2};
use serde::{Deserialize, Serialize};

use crate::api::{LowVoltWarning, TyreWarning, Vehicle, Vitals};
use crate::worker::{self, Command, Event};

const GREEN: Color32 = Color32::from_rgb(0x3d, 0xd6, 0x8c);
const AMBER: Color32 = Color32::from_rgb(0xff, 0xb0, 0x20);
const RED: Color32 = Color32::from_rgb(0xff, 0x4d, 0x4d);
const CARD: Color32 = Color32::from_rgb(0x1c, 0x1e, 0x22);
const MUTED: Color32 = Color32::from_rgb(0x9a, 0xa0, 0xa8);
const ACCENT: Color32 = Color32::from_rgb(0xd9, 0x6b, 0x27); // Polestar orange

#[derive(Serialize, Deserialize, Clone)]
struct Settings {
    psi: bool,
    miles: bool,
    /// Traction battery % at or below which the app shows a warning.
    low_battery_pct: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { psi: true, miles: true, low_battery_pct: 20.0 }
    }
}

enum Screen {
    Starting,
    Login { error: Option<String> },
    Dashboard,
}

pub struct DashApp {
    tx: Sender<Command>,
    rx: Receiver<Event>,
    screen: Screen,
    busy: Option<String>,
    error: Option<String>,
    email: String,
    password: String,
    show_password: bool,
    data: Option<(Vehicle, Vitals, u64)>,
    settings: Settings,
    settings_path: PathBuf,
    show_settings: bool,
    top_inset: f32,
    #[cfg(target_os = "android")]
    android: Option<winit::platform::android::activity::AndroidApp>,
    #[cfg(target_os = "android")]
    keyboard_shown: bool,
}

impl DashApp {
    pub fn new(cc: &eframe::CreationContext<'_>, data_dir: PathBuf, top_inset: f32) -> Self {
        let ctx = cc.egui_ctx.clone();
        ctx.set_visuals(egui::Visuals::dark());
        ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = Vec2::new(10.0, 10.0);
            s.spacing.button_padding = Vec2::new(14.0, 10.0);
        });

        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        worker::spawn(data_dir.clone(), ev_tx, cmd_rx, Box::new(move || ctx.request_repaint()));

        let settings_path = data_dir.join("settings.json");
        let settings = std::fs::read(&settings_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();

        Self {
            tx: cmd_tx,
            rx: ev_rx,
            screen: Screen::Starting,
            busy: Some("Starting…".into()),
            error: None,
            email: String::new(),
            password: String::new(),
            show_password: false,
            data: None,
            settings,
            settings_path,
            show_settings: false,
            top_inset,
            #[cfg(target_os = "android")]
            android: None,
            #[cfg(target_os = "android")]
            keyboard_shown: false,
        }
    }

    #[cfg(target_os = "android")]
    pub fn with_android(mut self, app: winit::platform::android::activity::AndroidApp) -> Self {
        self.android = Some(app);
        self
    }

    fn save_settings(&self) {
        if let Ok(b) = serde_json::to_vec(&self.settings) {
            let _ = std::fs::write(&self.settings_path, b);
        }
    }

    fn poll_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::NeedLogin(err) => {
                    self.busy = None;
                    self.data = None;
                    self.screen = Screen::Login { error: err };
                }
                Event::Busy(msg) => self.busy = Some(msg),
                Event::Data { vehicle, vitals, fetched_unix } => {
                    self.busy = None;
                    self.error = None;
                    self.password.clear();
                    self.data = Some((vehicle, vitals, fetched_unix));
                    self.screen = Screen::Dashboard;
                }
                Event::Error(e) => {
                    // Signed in but the data read failed: show the dashboard with the error
                    // (Refresh and Sign out stay available) instead of the sign-in form.
                    self.busy = None;
                    self.error = Some(e);
                    self.password.clear();
                    self.screen = Screen::Dashboard;
                }
            }
        }
    }

    #[cfg(target_os = "android")]
    fn sync_keyboard(&mut self, ctx: &egui::Context) {
        let want = ctx.egui_wants_keyboard_input();
        if want != self.keyboard_shown {
            if let Some(a) = &self.android {
                if want {
                    a.show_soft_input(true);
                } else {
                    a.hide_soft_input(true);
                }
            }
            self.keyboard_shown = want;
        }
    }
}

impl eframe::App for DashApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_events();
        let ctx = ui.ctx().clone();
        #[cfg(target_os = "android")]
        self.sync_keyboard(&ctx);

        Frame::new()
            .fill(Color32::from_rgb(0x0f, 0x10, 0x12))
            .inner_margin(Margin { left: 14, right: 14, top: self.top_inset as i8, bottom: 14 })
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    match self.screen {
                        Screen::Starting => {
                            ui.add_space(120.0);
                            ui.vertical_centered(|ui| {
                                ui.spinner();
                                ui.label(self.busy.clone().unwrap_or_default());
                            });
                        }
                        Screen::Login { .. } => self.login_ui(ui),
                        Screen::Dashboard => self.dashboard_ui(ui),
                    }
                });
            });
        let _ = ctx;
    }
}

fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    Frame::new()
        .fill(CARD)
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title.to_uppercase()).size(13.0).color(MUTED).strong());
            ui.add_space(4.0);
            add(ui);
        });
}

fn ago(unix: Option<i64>, now: u64) -> String {
    let Some(t) = unix.filter(|t| *t > 0) else { return "time unknown".into() };
    let d = now as i64 - t;
    match d {
        i64::MIN..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86399 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

impl DashApp {
    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let error = match &self.screen {
            Screen::Login { error } => error.clone(),
            _ => None,
        };
        ui.add_space(30.0);
        ui.label(RichText::new("Polestar Dash").size(30.0).strong());
        ui.label(RichText::new("Sign in with the same Polestar ID you use in the Polestar app.").color(MUTED));
        ui.add_space(16.0);

        card(ui, "Polestar ID", |ui| {
            ui.label("Email");
            ui.add(egui::TextEdit::singleline(&mut self.email).hint_text("you@example.com").desired_width(f32::INFINITY));
            ui.label("Password");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.password)
                        .password(!self.show_password)
                        .desired_width(ui.available_width() - 70.0),
                );
                if ui.button(if self.show_password { "Hide" } else { "Show" }).clicked() {
                    self.show_password = !self.show_password;
                }
            });
            ui.add_space(8.0);
            let busy = self.busy.is_some();
            ui.add_enabled_ui(!busy && !self.email.is_empty() && !self.password.is_empty(), |ui| {
                let btn = egui::Button::new(RichText::new("Sign in").size(17.0).color(Color32::WHITE))
                    .fill(ACCENT)
                    .min_size(Vec2::new(ui.available_width(), 46.0));
                if ui.add(btn).clicked() {
                    let _ = self.tx.send(Command::Login { email: self.email.trim().into(), password: self.password.clone() });
                }
            });
            if let Some(b) = &self.busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(b);
                });
            }
            if let Some(e) = error {
                ui.colored_label(RED, e);
            }
        });
        ui.add_space(8.0);
        ui.label(
            RichText::new(
                "Your password is sent only to Polestar ID and is never saved. The app keeps a sign-in token on this phone.",
            )
            .size(12.0)
            .color(MUTED),
        );
    }

    fn dashboard_ui(&mut self, ui: &mut egui::Ui) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

        // Header
        ui.horizontal(|ui| {
            let title = self
                .data
                .as_ref()
                .map(|(v, _, _)| format!("{} {}", v.model, v.model_year.clone().unwrap_or_default()))
                .unwrap_or_else(|| "Polestar".into());
            ui.label(RichText::new(title.trim()).size(24.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    self.show_settings = !self.show_settings;
                }
                ui.add_enabled_ui(self.busy.is_none(), |ui| {
                    if ui.button("Refresh").clicked() {
                        let _ = self.tx.send(Command::Refresh);
                    }
                });
            });
        });
        if let Some((v, _, fetched)) = &self.data {
            let reg = v.registration.clone().map(|r| format!("{r} · ")).unwrap_or_default();
            ui.label(RichText::new(format!("{reg}checked {}", ago(Some(*fetched as i64), now))).color(MUTED).size(13.0));
        }
        if let Some(b) = &self.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(b);
            });
        }
        if let Some(e) = &self.error {
            ui.colored_label(RED, format!("Couldn't update: {e}"));
        }

        if self.show_settings {
            self.settings_ui(ui);
        }

        let Some((_, vitals, _)) = self.data.clone() else { return };
        let s = self.settings.clone();

        // ---- Warnings banner ----
        let mut warnings: Vec<String> = Vec::new();
        if let Some(h) = &vitals.health {
            if h.low_voltage == LowVoltWarning::TooLow {
                warnings.push("12V battery is LOW – drive the car or plug it in soon so the 12V can recharge.".into());
            }
            for (name, t) in ["Front left", "Front right", "Rear left", "Rear right"].iter().zip(h.tyres.iter()) {
                match t.warning {
                    TyreWarning::VeryLow => warnings.push(format!("{name} tire pressure VERY LOW")),
                    TyreWarning::Low => warnings.push(format!("{name} tire pressure low")),
                    TyreWarning::High => warnings.push(format!("{name} tire pressure high")),
                    _ => {}
                }
            }
            if h.brake_fluid_low {
                warnings.push("Brake fluid level low".into());
            }
            if h.washer_fluid_low {
                warnings.push("Washer fluid low".into());
            }
        }
        if let Some(pct) = vitals.battery.as_ref().and_then(|b| b.charge_pct) {
            if pct <= s.low_battery_pct {
                warnings.push(format!("Traction battery at {pct:.0}% – time to charge"));
            }
        }
        if !warnings.is_empty() {
            Frame::new()
                .fill(Color32::from_rgb(0x3a, 0x12, 0x12))
                .stroke(Stroke::new(1.5, RED))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Attention").color(RED).strong().size(17.0));
                    for w in &warnings {
                        ui.label(RichText::new(format!("• {w}")).color(Color32::WHITE));
                    }
                });
        }

        // ---- Traction battery ----
        card(ui, "Traction battery", |ui| match &vitals.battery {
            Some(b) => {
                let pct = b.charge_pct.unwrap_or(0.0);
                let colour = if pct <= s.low_battery_pct { RED } else if pct <= s.low_battery_pct + 15.0 { AMBER } else { GREEN };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{pct:.0}%")).size(46.0).strong().color(colour));
                    ui.vertical(|ui| {
                        ui.add_space(8.0);
                        let range = if s.miles {
                            b.range_miles.filter(|m| *m > 0.0).or(b.range_km.map(|k| k * 0.621371)).map(|m| format!("{m:.0} mi"))
                        } else {
                            b.range_km.map(|k| format!("{k:.0} km"))
                        };
                        ui.label(RichText::new(range.unwrap_or("– range".into())).size(20.0));
                        ui.label(RichText::new(ago(b.updated_unix, now)).color(MUTED).size(12.0));
                    });
                });
                ui.add(egui::ProgressBar::new((pct / 100.0) as f32).fill(colour).desired_height(12.0));
                let status = match b.charging_status {
                    Some(1) => "Charging",
                    Some(2) => "Idle",
                    Some(3) => "Charging scheduled",
                    Some(4) => "Discharging",
                    Some(5) => "Charging error",
                    Some(6) => "Smart charging",
                    Some(7) => "Charging done",
                    Some(8) => "Smart charging paused",
                    _ => "Charging status unknown",
                };
                let mut line = format!("{status} · {}", if b.plugged_in { "plugged in" } else { "not plugged in" });
                if b.charging_status == Some(1) {
                    if let Some(w) = b.power_watts.filter(|w| *w > 0) {
                        line += &format!(" · {:.1} kW", w as f64 / 1000.0);
                    }
                    if let Some(m) = b.minutes_to_full.filter(|m| *m > 0) {
                        line += &format!(" · full in {}h {:02}m", m / 60, m % 60);
                    }
                }
                ui.label(RichText::new(line).color(MUTED));
            }
            None => {
                ui.label("No battery data returned.");
            }
        });

        // ---- 12V battery ----
        card(ui, "12V battery", |ui| match &vitals.health {
            Some(h) => {
                let (txt, col) = match h.low_voltage {
                    LowVoltWarning::Ok => ("OK", GREEN),
                    LowVoltWarning::TooLow => ("LOW", RED),
                    LowVoltWarning::Unknown => ("Not reported", MUTED),
                };
                ui.label(RichText::new(txt).size(30.0).strong().color(col));
                ui.label(
                    RichText::new("Polestar's cloud reports a low-voltage warning, not a 12V percentage.")
                        .size(12.0)
                        .color(MUTED),
                );
            }
            None => {
                ui.label("No health data returned.");
            }
        });

        // ---- Tyres ----
        card(ui, "Tire pressure", |ui| match &vitals.health {
            Some(h) => {
                let unit = if s.psi { "psi" } else { "kPa" };
                let fmt = |i: usize| {
                    let t = h.tyres[i];
                    let val = t.kpa.map(|k| if s.psi { format!("{:.0}", k * 0.145038) } else { format!("{k:.0}") });
                    let col = match t.warning {
                        TyreWarning::VeryLow => RED,
                        TyreWarning::Low | TyreWarning::High => AMBER,
                        TyreWarning::Ok => GREEN,
                        TyreWarning::Unknown => Color32::WHITE,
                    };
                    (val.unwrap_or("–".into()), col, t.warning)
                };
                let tile = |ui: &mut egui::Ui, label: &str, (val, col, w): (String, Color32, TyreWarning)| {
                    Frame::new()
                        .fill(Color32::from_rgb(0x26, 0x29, 0x2e))
                        .stroke(Stroke::new(if w.is_problem() { 2.0 } else { 0.0 }, col))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new(label).color(MUTED).size(12.0));
                                ui.label(RichText::new(val).size(28.0).strong().color(col));
                                ui.label(RichText::new(unit).color(MUTED).size(12.0));
                            });
                        });
                };
                ui.columns(2, |c| {
                    tile(&mut c[0], "Front left", fmt(0));
                    tile(&mut c[1], "Front right", fmt(1));
                });
                ui.columns(2, |c| {
                    tile(&mut c[0], "Rear left", fmt(2));
                    tile(&mut c[1], "Rear right", fmt(3));
                });
                ui.label(RichText::new(format!("Reported {}", ago(h.updated_unix, now))).color(MUTED).size(12.0));
            }
            None => {
                ui.label("No tire data returned.");
            }
        });

        // ---- Service ----
        if let Some(h) = &vitals.health {
            if h.days_to_service.unwrap_or(0) > 0 || h.distance_to_service_km.unwrap_or(0) > 0 {
                card(ui, "Next service", |ui| {
                    let mut parts = vec![];
                    if let Some(d) = h.days_to_service.filter(|d| *d > 0) {
                        parts.push(format!("{d} days"));
                    }
                    if let Some(k) = h.distance_to_service_km.filter(|k| *k > 0) {
                        parts.push(if s.miles { format!("{:.0} mi", k as f64 * 0.621371) } else { format!("{k} km") });
                    }
                    ui.label(RichText::new(parts.join(" or ")).size(18.0));
                });
            }
        }

        ui.add_space(6.0);
        ui.label(
            RichText::new("Unofficial app. Data comes from the same Polestar cloud the official app uses and can be a few minutes old.")
                .size(11.0)
                .color(MUTED),
        );
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        card(ui, "Settings", |ui| {
            changed |= ui.checkbox(&mut self.settings.psi, "Tire pressure in psi (off = kPa)").changed();
            changed |= ui.checkbox(&mut self.settings.miles, "Distances in miles (off = km)").changed();
            ui.label("Warn when traction battery is at or below:");
            changed |= ui.add(egui::Slider::new(&mut self.settings.low_battery_pct, 5.0..=50.0).suffix("%").step_by(5.0)).changed();
            ui.add_space(6.0);
            if ui.button("Sign out").clicked() {
                let _ = self.tx.send(Command::Logout);
                self.show_settings = false;
            }
        });
        if changed {
            self.save_settings();
        }
    }
}
