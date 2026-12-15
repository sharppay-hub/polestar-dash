//! The dashboard UI (egui). Runs identically on Android and desktop.

use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, TextureHandle, Vec2,
};
use serde::{Deserialize, Serialize};

use crate::api::{LowVoltWarning, TyreWarning, Vehicle, Vitals};
use crate::worker::{self, Command, Event};

// ---- Palette: midnight + electric accents ----
const BG: Color32 = Color32::from_rgb(0x0a, 0x0d, 0x14);
const CARD: Color32 = Color32::from_rgb(0x13, 0x18, 0x24);
const CARD_EDGE: Color32 = Color32::from_rgb(0x22, 0x2a, 0x3a);
const TRACK: Color32 = Color32::from_rgb(0x22, 0x29, 0x38);
const TEXT: Color32 = Color32::from_rgb(0xe8, 0xec, 0xf4);
const MUTED: Color32 = Color32::from_rgb(0x8a, 0x93, 0xa6);
const CYAN: Color32 = Color32::from_rgb(0x4f, 0xd1, 0xff);
const VIOLET: Color32 = Color32::from_rgb(0x8b, 0x7c, 0xff);
const GREEN: Color32 = Color32::from_rgb(0x3d, 0xdc, 0x97);
const AMBER: Color32 = Color32::from_rgb(0xff, 0xb5, 0x47);
const RED: Color32 = Color32::from_rgb(0xff, 0x5a, 0x6a);
const BLUE: Color32 = Color32::from_rgb(0x6a, 0xa8, 0xff);

/// Daily charging sweet spot shown on the dial.
const OPTIMAL_PCT: f64 = 90.0;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    psi: bool,
    miles: bool,
    /// Traction battery % at or below which the app shows a warning.
    low_battery_pct: f64,
    /// Cold-pressure targets from the door-pillar label.
    front_target_psi: f64,
    rear_target_psi: f64,
}

impl Default for Settings {
    fn default() -> Self {
        // 39 psi front and rear is the US Polestar 3 figure for 20" and 21" wheels.
        Self { psi: true, miles: true, low_battery_pct: 20.0, front_target_psi: 39.0, rear_target_psi: 39.0 }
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
    car_img: Option<TextureHandle>,
    #[cfg(target_os = "android")]
    android: Option<winit::platform::android::activity::AndroidApp>,
    #[cfg(target_os = "android")]
    keyboard_shown: bool,
}

fn load_car_texture(ctx: &egui::Context) -> Option<TextureHandle> {
    let img = image::load_from_memory(include_bytes!("../assets/car.png")).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture("car", color, egui::TextureOptions::LINEAR))
}

impl DashApp {
    pub fn new(cc: &eframe::CreationContext<'_>, data_dir: PathBuf, top_inset: f32) -> Self {
        let ctx = cc.egui_ctx.clone();
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.extreme_bg_color = Color32::from_rgb(0x0d, 0x11, 0x1a);
        visuals.selection.bg_fill = VIOLET;
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x1c, 0x23, 0x33);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x26, 0x2f, 0x44);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(12);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(12);
        visuals.widgets.active.corner_radius = CornerRadius::same(12);
        ctx.set_visuals(visuals);
        ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = Vec2::new(12.0, 12.0);
            s.spacing.button_padding = Vec2::new(16.0, 10.0);
        });
        let car_img = load_car_texture(&ctx);

        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        let repaint_ctx = ctx.clone();
        worker::spawn(data_dir.clone(), ev_tx, cmd_rx, Box::new(move || repaint_ctx.request_repaint()));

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
            car_img,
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
        #[cfg(target_os = "android")]
        {
            let ctx = ui.ctx().clone();
            self.sync_keyboard(&ctx);
        }

        Frame::new()
            .fill(BG)
            .inner_margin(Margin { left: 16, right: 16, top: self.top_inset as i8, bottom: 16 })
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.screen {
                    Screen::Starting => {
                        ui.add_space(140.0);
                        ui.vertical_centered(|ui| {
                            self.car_image(ui, 120.0);
                            ui.spinner();
                            ui.label(RichText::new(self.busy.clone().unwrap_or_default()).color(MUTED));
                        });
                    }
                    Screen::Login { .. } => self.login_ui(ui),
                    Screen::Dashboard => self.dashboard_ui(ui),
                });
            });
    }
}

// ---------- small drawing helpers ----------

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_EDGE))
        .corner_radius(CornerRadius::same(22))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title.to_uppercase()).size(12.5).color(MUTED).strong());
                ui.add_space(2.0);
            }
            add(ui);
        });
}

/// A pill-shaped status chip, centred on its row.
fn chip(ui: &mut egui::Ui, text: &str, col: Color32) {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(14.0), col);
    let size = galley.size() + Vec2::new(28.0, 12.0);
    let (row, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), size.y), Sense::hover());
    let rect = Rect::from_center_size(row.center(), size);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(20), col.gamma_multiply(0.16));
    p.rect_stroke(rect, CornerRadius::same(20), Stroke::new(1.0, col.gamma_multiply(0.6)), StrokeKind::Inside);
    p.galley(rect.center() - galley.size() / 2.0, galley, col);
}

/// Round icon button with a painted glyph (the bundled font has no icon glyphs).
fn icon_button(ui: &mut egui::Ui, kind: &str, enabled: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(44.0), if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    let fill = if resp.hovered() { Color32::from_rgb(0x26, 0x2f, 0x44) } else { Color32::from_rgb(0x1a, 0x21, 0x30) };
    p.circle_filled(rect.center(), 22.0, fill);
    p.circle_stroke(rect.center(), 22.0, Stroke::new(1.0, CARD_EDGE));
    let c = rect.center();
    let col = if enabled { TEXT } else { MUTED };
    let st = Stroke::new(2.2, col);
    match kind {
        "refresh" => {
            let r = 9.0;
            let pts: Vec<Pos2> = (0..=24)
                .map(|i| {
                    let a = -PI * 0.15 + i as f32 / 24.0 * PI * 1.6;
                    c + Vec2::angled(a) * r
                })
                .collect();
            p.add(egui::Shape::line(pts.clone(), st));
            let end = *pts.last().unwrap();
            let dir = Vec2::angled(-PI * 0.15 + PI * 1.6 + PI / 2.0);
            p.line_segment([end, end - dir.rot90() * 5.0 - dir * 1.0], st);
            p.line_segment([end, end + dir * 5.5 - dir.rot90() * 1.0], st);
        }
        _ => {
            // gear
            for i in 0..8 {
                let a = i as f32 * PI / 4.0;
                p.line_segment([c + Vec2::angled(a) * 7.0, c + Vec2::angled(a) * 11.0], Stroke::new(3.2, col));
            }
            p.circle_stroke(c, 7.5, st);
            p.circle_filled(c, 2.6, col);
        }
    }
    enabled && resp.clicked()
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

/// Colour and label for the traction battery level.
fn charge_status(pct: f64, low: f64) -> (Color32, &'static str) {
    if pct <= low {
        (RED, "Charge soon")
    } else if pct < 50.0 {
        (AMBER, "Getting low")
    } else if pct < OPTIMAL_PCT - 5.0 {
        (CYAN, "Good")
    } else if pct <= OPTIMAL_PCT + 2.0 {
        (GREEN, "Optimal")
    } else {
        (BLUE, "Above 90% daily optimum")
    }
}

/// Colour for a tyre from its pressure vs target, made at least as severe as the car's own warning.
fn tyre_colour(psi: Option<f64>, target: f64, warn: TyreWarning) -> (Color32, &'static str) {
    let mut sev = match psi {
        None => 0,
        Some(p) => {
            let d = p - target;
            if d < -5.0 {
                3
            } else if d < -2.0 || d > 4.0 {
                2
            } else {
                1
            }
        }
    };
    sev = sev.max(match warn {
        TyreWarning::VeryLow => 3,
        TyreWarning::Low | TyreWarning::High => 2,
        _ => 0,
    });
    let high = psi.map(|p| p - target > 4.0).unwrap_or(false) || warn == TyreWarning::High;
    match sev {
        3 => (RED, "Very low"),
        2 if high => (AMBER, "High"),
        2 => (AMBER, "Low"),
        1 => (GREEN, "OK"),
        _ => (MUTED, "No data"),
    }
}

// ---------- big graphics ----------

/// 240° arc gauge that fills with the charge, with a marker at the 90% optimum.
fn battery_dial(ui: &mut egui::Ui, pct: f64, col: Color32, centre_big: &str, centre_small: &str) {
    let w = ui.available_width().min(320.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), w * 0.86), Sense::hover());
    let p = ui.painter_at(rect);
    let c = Pos2::new(rect.center().x, rect.top() + w * 0.5);
    let r = w * 0.40;
    let thick = w * 0.075;
    let start = PI * 0.75; // 135°, i.e. lower-left
    let sweep = PI * 1.5; // 270°
    let ang = |f: f32| start + sweep * f;
    let seg = 120;

    // track
    let track: Vec<Pos2> = (0..=seg).map(|i| c + Vec2::angled(ang(i as f32 / seg as f32)) * r).collect();
    p.add(egui::Shape::line(track, Stroke::new(thick, TRACK)));

    // fill, gradient from violet to the status colour
    let frac = (pct / 100.0).clamp(0.0, 1.0) as f32;
    let n = ((seg as f32 * frac) as usize).max(1);
    for i in 0..n {
        let t0 = i as f32 / seg as f32;
        let t1 = (i + 1) as f32 / seg as f32;
        let colr = lerp_color(VIOLET, col, (t0 / frac.max(0.01)).powf(0.8));
        p.line_segment([c + Vec2::angled(ang(t0)) * r, c + Vec2::angled(ang(t1.min(frac))) * r], Stroke::new(thick, colr));
    }
    // rounded caps + glowing tip
    p.circle_filled(c + Vec2::angled(ang(0.0)) * r, thick / 2.0, VIOLET);
    let tip = c + Vec2::angled(ang(frac)) * r;
    p.circle_filled(tip, thick * 0.95, col.gamma_multiply(0.25));
    p.circle_filled(tip, thick / 2.0, col);
    p.circle_filled(tip, thick * 0.2, Color32::WHITE);

    // 90% optimum marker
    let a90 = ang(OPTIMAL_PCT as f32 / 100.0);
    let inner = c + Vec2::angled(a90) * (r - thick * 0.9);
    let outer = c + Vec2::angled(a90) * (r + thick * 0.9);
    p.line_segment([inner, outer], Stroke::new(3.0, GREEN));
    p.text(
        c + Vec2::angled(a90) * (r + thick * 1.9),
        Align2::CENTER_CENTER,
        "90%",
        FontId::proportional(13.0),
        GREEN,
    );

    // minor ticks every 10%
    for i in 0..=10 {
        let a = ang(i as f32 / 10.0);
        p.line_segment(
            [c + Vec2::angled(a) * (r - thick * 1.25), c + Vec2::angled(a) * (r - thick * 1.0)],
            Stroke::new(1.5, MUTED.gamma_multiply(0.6)),
        );
    }

    p.text(c - Vec2::new(0.0, w * 0.04), Align2::CENTER_CENTER, centre_big, FontId::proportional(w * 0.21), TEXT);
    p.text(c + Vec2::new(0.0, w * 0.12), Align2::CENTER_CENTER, centre_small, FontId::proportional(w * 0.065), MUTED);
}

/// Top-down car with four tyres; the pressure is printed inside each tyre.
fn tyre_diagram(ui: &mut egui::Ui, tyres: [(String, Color32, &'static str); 4], unit: &str) {
    let w = ui.available_width();
    let h = 330.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter_at(rect);
    let c = rect.center();

    // car body (top view)
    let body = Rect::from_center_size(c, Vec2::new(w * 0.34, h * 0.88));
    p.rect_filled(body, CornerRadius::same(44), Color32::from_rgb(0x1d, 0x25, 0x36));
    p.rect_stroke(body, CornerRadius::same(44), Stroke::new(1.5, Color32::from_rgb(0x34, 0x3f, 0x57)), StrokeKind::Inside);
    // windscreen, roof, rear glass
    let ws = Rect::from_min_max(body.left_top() + Vec2::new(10.0, h * 0.20), body.right_top() + Vec2::new(-10.0, h * 0.33));
    p.rect_filled(ws, CornerRadius::same(10), Color32::from_rgb(0x0e, 0x14, 0x22));
    let roof = Rect::from_min_max(ws.left_bottom() + Vec2::new(4.0, 6.0), ws.right_bottom() + Vec2::new(-4.0, h * 0.28));
    p.rect_filled(roof, CornerRadius::same(8), Color32::from_rgb(0x16, 0x1d, 0x2b));
    let rg = Rect::from_min_max(roof.left_bottom() + Vec2::new(-2.0, 6.0), roof.right_bottom() + Vec2::new(2.0, h * 0.10));
    p.rect_filled(rg, CornerRadius::same(8), Color32::from_rgb(0x0e, 0x14, 0x22));
    // light bars
    p.line_segment(
        [body.left_top() + Vec2::new(18.0, 10.0), body.right_top() + Vec2::new(-18.0, 10.0)],
        Stroke::new(3.0, CYAN),
    );
    p.line_segment(
        [body.left_bottom() + Vec2::new(18.0, -10.0), body.right_bottom() + Vec2::new(-18.0, -10.0)],
        Stroke::new(3.0, RED),
    );
    p.text(body.center_top() + Vec2::new(0.0, -2.0), Align2::CENTER_BOTTOM, "FRONT", FontId::proportional(10.0), MUTED);

    // tyres
    let tw = (w * 0.2).clamp(64.0, 96.0);
    let th = h * 0.36;
    let gap = 10.0;
    let xs = [body.left() - gap - tw / 2.0, body.right() + gap + tw / 2.0];
    let ys = [c.y - h * 0.25, c.y + h * 0.25];
    let names = ["Front left", "Front right", "Rear left", "Rear right"];
    for (i, (val, col, status)) in tyres.iter().enumerate() {
        let centre = Pos2::new(xs[i % 2], ys[i / 2]);
        let tr = Rect::from_center_size(centre, Vec2::new(tw, th));
        // glow
        p.rect_filled(tr.expand(5.0), CornerRadius::same(22), col.gamma_multiply(0.14));
        // rubber
        p.rect_filled(tr, CornerRadius::same(18), Color32::from_rgb(0x15, 0x17, 0x1d));
        // tread grooves
        let groove = Stroke::new(2.0, Color32::from_rgb(0x24, 0x27, 0x30));
        for k in 1..9 {
            let y = tr.top() + th * k as f32 / 9.0;
            p.line_segment([Pos2::new(tr.left() + 5.0, y), Pos2::new(tr.left() + 14.0, y - 5.0)], groove);
            p.line_segment([Pos2::new(tr.right() - 5.0, y), Pos2::new(tr.right() - 14.0, y - 5.0)], groove);
        }
        // coloured inner band where the reading sits
        let band = tr.shrink2(Vec2::new(16.0, 14.0));
        p.rect_filled(band, CornerRadius::same(12), col.gamma_multiply(0.18));
        p.rect_stroke(tr, CornerRadius::same(18), Stroke::new(2.5, *col), StrokeKind::Inside);
        p.text(band.center() - Vec2::new(0.0, 10.0), Align2::CENTER_CENTER, val, FontId::proportional(28.0), *col);
        p.text(band.center() + Vec2::new(0.0, 16.0), Align2::CENTER_CENTER, unit, FontId::proportional(12.0), MUTED);
        // label outside the tyre
        let label_pos = if i / 2 == 0 { tr.center_top() - Vec2::new(0.0, 4.0) } else { tr.center_bottom() + Vec2::new(0.0, 4.0) };
        let align = if i / 2 == 0 { Align2::CENTER_BOTTOM } else { Align2::CENTER_TOP };
        let _ = names;
        p.text(label_pos, align, *status, FontId::proportional(11.5), *col);
    }
}

/// Small 12V battery pictogram.
fn battery_icon(ui: &mut egui::Ui, col: Color32, ok: Option<bool>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(64.0, 42.0), Sense::hover());
    let p = ui.painter();
    let body = Rect::from_min_size(rect.min + Vec2::new(0.0, 8.0), Vec2::new(60.0, 32.0));
    p.rect_stroke(body, CornerRadius::same(6), Stroke::new(2.5, col), StrokeKind::Inside);
    p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(10.0, 2.0), Vec2::new(10.0, 6.0)), 2.0, col);
    p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(40.0, 2.0), Vec2::new(10.0, 6.0)), 2.0, col);
    let fill_w = match ok {
        Some(true) => 48.0,
        Some(false) => 12.0,
        None => 0.0,
    };
    if fill_w > 0.0 {
        p.rect_filled(Rect::from_min_size(body.min + Vec2::new(6.0, 6.0), Vec2::new(fill_w, 20.0)), 3.0, col.gamma_multiply(0.8));
    }
}

impl DashApp {
    fn car_image(&self, ui: &mut egui::Ui, size: f32) {
        if let Some(t) = &self.car_img {
            ui.add(egui::Image::new(egui::load::SizedTexture::new(t.id(), Vec2::splat(size))).corner_radius(size * 0.22));
        }
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let error = match &self.screen {
            Screen::Login { error } => error.clone(),
            _ => None,
        };
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            self.car_image(ui, 132.0);
            ui.label(RichText::new("My Polestar 3").size(32.0).color(TEXT).strong());
            ui.label(RichText::new("Sign in with the Polestar ID you use in the Polestar app.").color(MUTED));
        });
        ui.add_space(12.0);

        card(ui, "", |ui| {
            ui.label(RichText::new("Email").color(MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut self.email)
                    .hint_text("you@example.com")
                    .margin(Margin::symmetric(12, 10))
                    .desired_width(f32::INFINITY),
            );
            ui.label(RichText::new("Password").color(MUTED));
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.password)
                        .password(!self.show_password)
                        .margin(Margin::symmetric(12, 10))
                        .desired_width(ui.available_width() - 84.0),
                );
                if ui.button(if self.show_password { "Hide" } else { "Show" }).clicked() {
                    self.show_password = !self.show_password;
                }
            });
            ui.add_space(8.0);
            let busy = self.busy.is_some();
            ui.add_enabled_ui(!busy && !self.email.is_empty() && !self.password.is_empty(), |ui| {
                let btn = egui::Button::new(RichText::new("Sign in").size(18.0).color(Color32::WHITE).strong())
                    .fill(VIOLET)
                    .corner_radius(CornerRadius::same(16))
                    .min_size(Vec2::new(ui.available_width(), 52.0));
                if ui.add(btn).clicked() {
                    let _ = self.tx.send(Command::Login { email: self.email.trim().into(), password: self.password.clone() });
                }
            });
            if let Some(b) = &self.busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(b).color(MUTED));
                });
            }
            if let Some(e) = error {
                ui.colored_label(RED, e);
            }
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new("Your password goes only to Polestar ID and is never saved. A sign-in token is kept on this phone.")
                .size(12.0)
                .color(MUTED),
        );
    }

    fn dashboard_ui(&mut self, ui: &mut egui::Ui) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

        // ---- Header ----
        ui.horizontal(|ui| {
            self.car_image(ui, 56.0);
            ui.vertical(|ui| {
                ui.add_space(2.0);
                ui.label(RichText::new("My Polestar 3").size(24.0).color(TEXT).strong());
                let sub = match &self.data {
                    Some((v, _, fetched)) => {
                        let year = v.model_year.clone().map(|y| format!("{y} · ")).unwrap_or_default();
                        format!("{year}updated {}", ago(Some(*fetched as i64), now))
                    }
                    None => "No data yet".into(),
                };
                ui.label(RichText::new(sub).color(MUTED).size(13.0));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, "settings", true) {
                    self.show_settings = !self.show_settings;
                }
                if icon_button(ui, "refresh", self.busy.is_none()) {
                    let _ = self.tx.send(Command::Refresh);
                }
            });
        });
        if let Some(b) = &self.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(b).color(MUTED));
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
        let target = |i: usize| if i < 2 { s.front_target_psi } else { s.rear_target_psi };

        // ---- Warnings banner ----
        let mut warnings: Vec<String> = Vec::new();
        if let Some(h) = &vitals.health {
            if h.low_voltage == LowVoltWarning::TooLow {
                warnings.push("12V battery is low. Drive the car or plug it in soon so the 12V can recharge.".into());
            }
            for (i, (name, t)) in ["Front left", "Front right", "Rear left", "Rear right"].iter().zip(h.tyres.iter()).enumerate() {
                let (col, label) = tyre_colour(t.kpa.map(|k| k * 0.145038), target(i), t.warning);
                if col == RED || col == AMBER {
                    warnings.push(format!("{name} tire: {}", label.to_lowercase()));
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
                warnings.push(format!("Traction battery at {pct:.0}%. Time to charge."));
            }
        }
        if !warnings.is_empty() {
            Frame::new()
                .fill(Color32::from_rgb(0x2a, 0x10, 0x18))
                .stroke(Stroke::new(1.5, RED))
                .corner_radius(CornerRadius::same(22))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Needs attention").color(RED).strong().size(17.0));
                    for w in &warnings {
                        ui.label(RichText::new(format!("•  {w}")).color(TEXT));
                    }
                });
        }

        // ---- Traction battery dial ----
        card(ui, "Traction battery", |ui| match &vitals.battery {
            Some(b) => {
                let pct = b.charge_pct.unwrap_or(0.0);
                let (col, label) = charge_status(pct, s.low_battery_pct);
                let range = if s.miles {
                    b.range_miles.filter(|m| *m > 0.0).or(b.range_km.map(|k| k * 0.621371)).map(|m| format!("{m:.0} mi range"))
                } else {
                    b.range_km.map(|k| format!("{k:.0} km range"))
                };
                battery_dial(ui, pct, col, &format!("{pct:.0}%"), &range.unwrap_or_default());
                chip(ui, label, col);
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
                let mut line = format!("{status} · {}", if b.plugged_in { "plugged in" } else { "unplugged" });
                if b.charging_status == Some(1) {
                    if let Some(w) = b.power_watts.filter(|w| *w > 0) {
                        line += &format!(" · {:.1} kW", w as f64 / 1000.0);
                    }
                    if let Some(m) = b.minutes_to_full.filter(|m| *m > 0) {
                        line += &format!(" · full in {}h {:02}m", m / 60, m % 60);
                    }
                }
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(line).color(MUTED));
                    ui.label(RichText::new(format!("Reported {}", ago(b.updated_unix, now))).color(MUTED).size(12.0));
                });
            }
            None => {
                ui.label(RichText::new("No battery data returned.").color(MUTED));
            }
        });

        // ---- 12V + service side by side ----
        let health = vitals.health.clone();
        ui.columns(2, |cols| {
            card(&mut cols[0], "12V battery", |ui| {
                let (txt, col, ok) = match health.as_ref().map(|h| h.low_voltage) {
                    Some(LowVoltWarning::Ok) => ("Healthy", GREEN, Some(true)),
                    Some(LowVoltWarning::TooLow) => ("Low", RED, Some(false)),
                    _ => ("No report", MUTED, None),
                };
                battery_icon(ui, col, ok);
                ui.label(RichText::new(txt).size(22.0).color(col).strong());
            });
            card(&mut cols[1], "Next service", |ui| {
                let h = health.as_ref();
                let days = h.and_then(|h| h.days_to_service).filter(|d| *d > 0);
                let dist = h.and_then(|h| h.distance_to_service_km).filter(|k| *k > 0);
                match (days, dist) {
                    (None, None) => {
                        ui.label(RichText::new("Not reported").color(MUTED));
                    }
                    _ => {
                        if let Some(d) = days {
                            ui.label(RichText::new(format!("{d}")).size(30.0).color(TEXT).strong());
                            ui.label(RichText::new("days").color(MUTED));
                        }
                        if let Some(k) = dist {
                            let txt = if s.miles { format!("or {:.0} mi", k as f64 * 0.621371) } else { format!("or {k} km") };
                            ui.label(RichText::new(txt).color(MUTED));
                        }
                    }
                }
            });
        });

        // ---- Tyres ----
        card(ui, "Tire pressure", |ui| match &vitals.health {
            Some(h) => {
                let unit = if s.psi { "psi" } else { "kPa" };
                let tyres: [(String, Color32, &'static str); 4] = std::array::from_fn(|i| {
                    let t = h.tyres[i];
                    let psi = t.kpa.map(|k| k * 0.145038);
                    let (col, label) = tyre_colour(psi, target(i), t.warning);
                    let val = t.kpa.map(|k| if s.psi { format!("{:.0}", k * 0.145038) } else { format!("{k:.0}") });
                    (val.unwrap_or("–".into()), col, label)
                });
                tyre_diagram(ui, tyres, unit);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Target {:.0} psi front / {:.0} psi rear (cold) · reported {}",
                            s.front_target_psi,
                            s.rear_target_psi,
                            ago(h.updated_unix, now)
                        ))
                        .color(MUTED)
                        .size(12.0),
                    );
                });
            }
            None => {
                ui.label(RichText::new("No tire data returned.").color(MUTED));
            }
        });

        ui.add_space(4.0);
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
            ui.label(RichText::new("Warn when the traction battery is at or below").color(MUTED));
            changed |= ui.add(egui::Slider::new(&mut self.settings.low_battery_pct, 5.0..=50.0).suffix("%").step_by(5.0)).changed();
            ui.label(RichText::new("Tire targets (cold, from the driver's door-pillar label)").color(MUTED));
            changed |= ui
                .add(egui::Slider::new(&mut self.settings.front_target_psi, 30.0..=50.0).step_by(1.0).text("front psi"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut self.settings.rear_target_psi, 30.0..=50.0).step_by(1.0).text("rear psi"))
                .changed();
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
