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
            tx,
            repaint,
            step: Arc::new(Mutex::new(String::new())),
        };
        w.tokens = w.load();
        if std::env::var_os("POLESTAR_DEMO").is_some() {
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
        if self.vehicle.is_none() {
            self.busy("Loading the cars on your account…");
            let cars = s.vehicles(&t).await?;
            // Prefer a Polestar 3 if the account has several cars.
            let car = cars
                .iter()
                .find(|c| c.model.contains('3'))
                .or(cars.first())
                .cloned()
                .ok_or_else(|| Error::Api("No cars found on this Polestar ID".into()))?;
            self.vehicle = Some(car);
        }
        let v = self.vehicle.clone().unwrap();
        self.busy("Reading battery and tires…");
        let s = self.session.as_ref().unwrap();
        let vitals = s.vitals(&t, &v.vin).await?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        self.send(Event::Data { vehicle: v, vitals, fetched_unix: now });
        Ok(())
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
        },
        fetched_unix: now,
    }
}
