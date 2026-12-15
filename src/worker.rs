//! Background thread that owns the network session and tokens.
//! The UI sends `Command`s and receives `Event`s; it never blocks.

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::api::{self, auth, Error, Session, Tokens, Vehicle, Vitals};

/// How often the dashboard refreshes by itself while the app is open.
const AUTO_REFRESH: Duration = Duration::from_secs(10 * 60);
/// Longest any one sign-in or update may take before we give up and say where it stuck.
const OP_TIMEOUT: Duration = Duration::from_secs(90);

pub enum Command {
    Login { email: String, password: String },
    Refresh,
    Logout,
}

pub enum Event {
    NeedLogin(Option<String>),
    Busy(String),
    Data { vehicle: Vehicle, vitals: Vitals, fetched_unix: u64 },
    Error(String),
}

struct Worker {
    store: PathBuf,
    tokens: Option<Tokens>,
    session: Option<Session>,
    vehicle: Option<Vehicle>,
    car_count: usize,
    tx: Sender<Event>,
    repaint: Box<dyn Fn() + Send>,
    /// Last progress message, so a timeout or crash can say where it happened.
    step: Arc<Mutex<String>>,
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown error".into())
}

pub fn spawn(store_dir: PathBuf, tx: Sender<Event>, rx: Receiver<Command>, repaint: Box<dyn Fn() + Send>) {
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
        let _ = std::fs::create_dir_all(&store_dir);
        let mut w = Worker {
            store: store_dir.join("tokens.json"),
            tokens: None,
            session: None,
            vehicle: None,
            car_count: 0,
            tx,
            repaint,
            step: Arc::new(Mutex::new(String::new())),
        };
        w.tokens = w.load();
        if std::env::var_os("POLESTAR_DEMO").is_some() {
            demo_history(&store_dir);
            w.send(demo());
        } else if w.tokens.is_some() {
            w.run(&rt, Command::Refresh);
        } else {
            w.send(Event::NeedLogin(None));
        }
        loop {
            let cmd = match rx.recv_timeout(AUTO_REFRESH) {
                Ok(c) => c,
                Err(RecvTimeoutError::Timeout) => {
                    if w.tokens.is_some() {
                        Command::Refresh
                    } else {
                        continue;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            w.run(&rt, cmd);
        }
    });
}

impl Worker {
    /// Runs one command with a time limit and crash guard, so the UI never spins forever.
    fn run(&mut self, rt: &tokio::runtime::Runtime, cmd: Command) {
        let is_login = matches!(cmd, Command::Login { .. });
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            rt.block_on(async {
                let work = async {
                    match cmd {
                        Command::Login { email, password } => self.login(&email, &password).await,
                        Command::Refresh => self.refresh().await,
                        Command::Logout => self.logout(None),
                    }
                };
                tokio::time::timeout(OP_TIMEOUT, work).await.is_ok()
            })
        }));
        let step = self.step.lock().map(|s| s.clone()).unwrap_or_default();
        let problem = match result {
            Ok(true) => return,
            Ok(false) => format!("Timed out after {}s at step: {step}", OP_TIMEOUT.as_secs()),
            Err(p) => format!("App error at step: {step} ({})", panic_text(p)),
        };
        log::error!("{problem}");
        self.session = None;
        if is_login || self.tokens.is_none() {
            self.send(Event::NeedLogin(Some(problem)));
        } else {
            self.send(Event::Error(problem));
        }
    }

    fn busy(&self, msg: &str) {
        if let Ok(mut s) = self.step.lock() {
            *s = msg.trim_end_matches('…').to_string();
        }
        log::info!("{msg}");
        self.send(Event::Busy(msg.into()));
    }

    fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        (self.repaint)();
    }

    fn load(&self) -> Option<Tokens> {
        serde_json::from_slice(&std::fs::read(&self.store).ok()?).ok()
    }

    fn save(&self) {
        if let Some(t) = &self.tokens {
            if let Ok(json) = serde_json::to_vec(t) {
                let _ = std::fs::write(&self.store, json);
            }
        }
    }

    fn logout(&mut self, reason: Option<String>) {
        self.tokens = None;
        self.session = None;
        self.vehicle = None;
        let _ = std::fs::remove_file(&self.store);
        let _ = std::fs::remove_file(self.store.with_file_name("vin.txt"));
        self.send(Event::NeedLogin(reason));
    }

    async fn login(&mut self, email: &str, password: &str) {
        self.busy("Signing in to Polestar ID…");
        match auth::login(email, password).await {
            Ok(t) => {
                // Only tokens are stored, never the password.
                self.tokens = Some(t);
                self.save();
                self.refresh().await;
            }
            Err(e) => self.send(Event::NeedLogin(Some(format!("Sign-in failed: {e}")))),
        }
    }

    async fn valid_tokens(&mut self) -> Result<Tokens, Error> {
        let t = self.tokens.clone().ok_or(Error::NeedLogin)?;
        if !t.is_expired() {
            return Ok(t);
        }
        let fresh = auth::refresh(&t).await?;
        self.tokens = Some(fresh.clone());
        self.session = None; // reconnect with the new token
        self.save();
        Ok(fresh)
    }

    async fn fetch(&mut self) -> Result<(), Error> {
        let t = self.valid_tokens().await?;
        if self.session.is_none() {
            self.busy("Finding your car's data server…");
            self.session = Some(Session::connect(&t).await?);
        }
        let s = self.session.as_ref().unwrap();
        let vin_file = self.store.with_file_name("vin.txt");

        // Fast path: the car that worked last time.
        if let Some(v) = self.vehicle.clone() {
            self.busy("Reading battery and tires…");
            match s.vitals(&t, &v.vin).await {
                Ok(vitals) => return Ok(self.deliver(v, vitals)),
                Err(Error::Api(msg)) if msg.contains("gRPC 7") => self.vehicle = None, // re-pick below
                Err(e) => return Err(e),
            }
        }

        self.busy("Loading the cars on your account…");
        let mut cars = s.vehicles(&t).await?;
        if cars.is_empty() {
            return Err(Error::Api("No cars found on this Polestar ID".into()));
        }
        self.car_count = cars.len();
        // Try order: the remembered car, then any Polestar 3, then newest model year first.
        let remembered = std::fs::read_to_string(&vin_file).unwrap_or_default();
        cars.sort_by_key(|c| {
            let year: i64 = c.model_year.as_deref().and_then(|y| y.parse().ok()).unwrap_or(0);
            (c.vin != remembered.trim(), !c.model.contains('3'), -year)
        });

        let mut denied: Vec<String> = Vec::new();
        for (i, car) in cars.iter().enumerate() {
            let tail: String = car.vin.chars().skip(car.vin.chars().count().saturating_sub(6)).collect();
            let label = format!("{} {} (VIN …{tail})", car.model, car.model_year.clone().unwrap_or_default());
            self.busy(&format!("Reading battery and tires: car {} of {}…", i + 1, cars.len()));
            match s.vitals(&t, &car.vin).await {
                Ok(vitals) => {
                    let _ = std::fs::write(&vin_file, &car.vin);
                    self.vehicle = Some(car.clone());
                    return Ok(self.deliver(car.clone(), vitals));
                }
                Err(Error::Api(msg)) if msg.contains("gRPC 7") => {
                    log::warn!("{label}: {msg}");
                    let privacy = s.privacy_summary(&t, &car.vin).await;
                    denied.push(format!("{label}: permission denied. {privacy}"));
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::Api(format!(
            "Polestar refused data for every car on this account ({}):\n{}",
            cars.len(),
            denied.join("\n")
        )))
    }

    fn deliver(&self, vehicle: Vehicle, vitals: Vitals) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // Save a sample for the consumption history.
        if let Some(dir) = self.store.parent() {
            let b = vitals.battery.as_ref();
            if vitals.odometer_km.is_some() || b.and_then(|b| b.charge_pct).is_some() {
                crate::history::append(
                    dir,
                    crate::history::Sample {
                        t: now as i64,
                        odo_km: vitals.odometer_km,
                        soc: b.and_then(|b| b.charge_pct),
                        charging: b.map(|b| b.charging_status == Some(1)).unwrap_or(false),
                    },
                );
            }
        }
        self.send(Event::Data { vehicle, vitals, fetched_unix: now });
    }

    async fn refresh(&mut self) {
        self.busy("Updating…");
        match self.fetch().await {
            Ok(()) => {}
            Err(Error::NeedLogin) => {
                // The access token may have been revoked early: try a refresh once.
                if let Some(t) = self.tokens.clone() {
                    if let Ok(fresh) = api::auth::refresh(&t).await {
                        self.tokens = Some(fresh);
                        self.session = None;
                        self.save();
                        if self.fetch().await.is_ok() {
                            return;
                        }
                    }
                }
                self.logout(Some("Your session expired. Please sign in again.".into()));
            }
            Err(e) => {
                self.session = None; // reconnect next time
                let step = self.step.lock().map(|s| s.clone()).unwrap_or_default();
                self.send(Event::Error(format!("{e} (at step: {step})")));
            }
        }
    }
}

/// Sample data for trying the UI without an account (`POLESTAR_DEMO=1`).
fn demo() -> Event {
    use crate::api::*;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let t = |kpa: f64, w| Tyre { kpa: Some(kpa), warning: w };
    Event::Data {
        vehicle: Vehicle { vin: "DEMO".into(), model: "Polestar 3".into(), model_year: Some("2025".into()), registration: None },
        vitals: Vitals {
            battery: Some(Battery {
                charge_pct: Some(64.0),
                range_km: Some(330.0),
                range_miles: Some(205.0),
                charging_status: Some(1),
                plugged_in: true,
                minutes_to_full: Some(95),
                power_watts: Some(11000),
                updated_unix: Some(now as i64 - 240),
                avg_consumption: Some(21.4),
                avg_since_charge: Some(20.6),
            }),
            health: Some(Health {
                low_voltage: LowVoltWarning::TooLow,
                tyres: [t(262.0, TyreWarning::Ok), t(259.0, TyreWarning::Ok), t(218.0, TyreWarning::Low), t(265.0, TyreWarning::Ok)],
                days_to_service: Some(212),
                distance_to_service_km: Some(18400),
                washer_fluid_low: false,
                brake_fluid_low: false,
                updated_unix: Some(now as i64 - 3700),
            }),
            odometer_km: Some(18_650.0),
        },
        fetched_unix: now,
    }
}

/// Writes a fake month of samples for demo mode (only if no history exists yet).
fn demo_history(dir: &std::path::Path) {
    use crate::history::Sample;
    if !crate::history::load(dir).is_empty() {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let mut odo = 17_200.0;
    let mut soc: f64 = 90.0;
    let mut t = now - 40 * 86_400;
    let mut seed: u64 = 7;
    let mut rnd = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 33) as f64) / (u32::MAX as f64 / 2.0)
    };
    let mut lines = String::new();
    while t < now - 3600 {
        let km = 15.0 + rnd() * 70.0 * if rnd() > 0.8 { 2.5 } else { 1.0 };
        let eff = 19.0 + rnd() * 9.0; // kWh/100 km
        odo += km;
        soc -= km * eff / 100.0 / 107.0 * 100.0;
        let mut s = Sample { t, odo_km: Some(odo), soc: Some(soc), charging: false };
        lines += &(serde_json::to_string(&s).unwrap() + "\n");
        if soc < 35.0 {
            soc = 90.0;
            s = Sample { t: t + 4 * 3600, odo_km: Some(odo), soc: Some(soc), charging: false };
            lines += &(serde_json::to_string(&s).unwrap() + "\n");
        }
        t += 86_400;
    }
    let _ = std::fs::write(dir.join("history.jsonl"), lines);
}
