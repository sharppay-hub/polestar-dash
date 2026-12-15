//! Background thread that owns the network session and tokens.
//! The UI sends `Command`s and receives `Event`s; it never blocks.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use crate::api::{self, auth, Error, Session, Tokens, Vehicle, Vitals};

/// How often the dashboard refreshes by itself while the app is open.
const AUTO_REFRESH: Duration = Duration::from_secs(10 * 60);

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
        };
        w.tokens = w.load();
        if std::env::var_os("POLESTAR_DEMO").is_some() {
            w.send(demo());
        } else if w.tokens.is_some() {
            rt.block_on(w.refresh());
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
            match cmd {
                Command::Login { email, password } => rt.block_on(w.login(&email, &password)),
                Command::Refresh => rt.block_on(w.refresh()),
                Command::Logout => w.logout(None),
            }
        }
    });
}

impl Worker {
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
        self.send(Event::Busy("Signing in to Polestar ID…".into()));
        match auth::login(email, password).await {
            Ok(t) => {
                // Only tokens are stored, never the password.
                self.tokens = Some(t);
                self.save();
                self.refresh().await;
            }
            Err(e) => self.send(Event::NeedLogin(Some(e.to_string()))),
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
            self.session = Some(Session::connect(&t).await?);
        }
        let s = self.session.as_ref().unwrap();
        if self.vehicle.is_none() {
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
        let vitals = s.vitals(&t, &v.vin).await?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        self.send(Event::Data { vehicle: v, vitals, fetched_unix: now });
        Ok(())
    }

    async fn refresh(&mut self) {
        self.send(Event::Busy("Updating…".into()));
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
                self.send(Event::Error(e.to_string()));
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
