//! Unofficial Polestar cloud client: vehicle list + battery + health.
//!
//! The car itself is never contacted; this reads the same cloud cache the
//! official Polestar app reads (Volvo "C3" gRPC backend).

pub mod auth;
pub mod proto;

use proto::FieldsExt;
use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;

pub use auth::Tokens;

const C3_DISCOVERY_URL: &str = "https://cnepmob.volvocars.com/";
const C3_ACCEPT: &str = "application/volvo.cloud.cnepmob.v1+json";
const GRAPHQL_URL: &str = "https://pc-api.polestar.com/eu-north-1/app-backend/api/graphql";
// The C3 server rejects gRPC clients that don't look like the Java app.
const GRPC_UA: &str = "grpc-java-okhttp/1.68.2";
const APP_UA: &str = "PolestarApp/5.11.0b1111 Android/14";

const BATTERY_SVC: &str = "/services.vehiclestates.battery.BatteryService";
const HEALTH_SVC: &str = "/services.vehiclestates.health.HealthService";
const ODOMETER_SVC: &str = "/services.vehiclestates.odometer.OdometerService";
const PRIVACY_SVC: &str = "/userServices.PrivacySettings";

#[derive(Debug)]
pub enum Error {
    Http(reqwest::Error),
    Auth(String),
    NeedLogin,
    Api(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Http(e) => write!(f, "Network error: {e}"),
            Error::Auth(m) => write!(f, "{m}"),
            Error::NeedLogin => write!(f, "Please sign in again"),
            Error::Api(m) => write!(f, "{m}"),
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Http(e)
    }
}

#[derive(Debug, Clone)]
pub struct Vehicle {
    pub vin: String,
    pub model: String,
    pub model_year: Option<String>,
    pub registration: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TyreWarning {
    Unknown,
    Ok,
    VeryLow,
    Low,
    High,
}

impl TyreWarning {
    fn from(v: Option<i64>) -> Self {
        match v {
            Some(1) => Self::Ok,
            Some(2) => Self::VeryLow,
            Some(3) => Self::Low,
            Some(4) => Self::High,
            _ => Self::Unknown,
        }
    }
    pub fn is_problem(self) -> bool {
        matches!(self, Self::VeryLow | Self::Low | Self::High)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowVoltWarning {
    Unknown,
    Ok,
    TooLow,
}

#[derive(Debug, Clone, Copy)]
pub struct Tyre {
    pub kpa: Option<f64>,
    pub warning: TyreWarning,
}

#[derive(Debug, Clone, Default)]
pub struct Battery {
    pub charge_pct: Option<f64>,
    pub range_km: Option<f64>,
    pub range_miles: Option<f64>,
    pub charging_status: Option<i64>,
    pub plugged_in: bool,
    pub minutes_to_full: Option<i64>,
    pub power_watts: Option<i64>,
    pub updated_unix: Option<i64>,
    /// Car-computed average consumption, kWh/100 km.
    pub avg_consumption: Option<f64>,
    /// Car-computed average consumption since the last charge, kWh/100 km.
    pub avg_since_charge: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct Health {
    pub low_voltage: LowVoltWarning,
    /// Order: front-left, front-right, rear-left, rear-right.
    pub tyres: [Tyre; 4],
    pub days_to_service: Option<i64>,
    pub distance_to_service_km: Option<i64>,
    pub washer_fluid_low: bool,
    pub brake_fluid_low: bool,
    pub updated_unix: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Vitals {
    pub battery: Option<Battery>,
    pub health: Option<Health>,
    pub odometer_km: Option<f64>,
}

pub struct Session {
    http: Client,
    grpc: Client,
    grpc_base: String,
}

impl Session {
    /// Finds the gRPC host for this account.
    pub async fn connect(tokens: &Tokens) -> Result<Session, Error> {
        let http = Client::builder().timeout(Duration::from_secs(30)).build()?;
        let grpc = Client::builder()
            .http2_prior_knowledge()
            .timeout(Duration::from_secs(25))
            .build()?;

        #[derive(Deserialize)]
        struct C3 {
            #[serde(rename = "grpcHost")]
            grpc_host: Option<String>,
            #[serde(rename = "grpcPort")]
            grpc_port: Option<u16>,
        }
        #[derive(Deserialize)]
        struct Disc {
            c3: Option<C3>,
        }
        let r = http
            .get(C3_DISCOVERY_URL)
            .bearer_auth(&tokens.access_token)
            .header("Accept", C3_ACCEPT)
            .send()
            .await?;
        if r.status() == 401 {
            return Err(Error::NeedLogin);
        }
        if !r.status().is_success() {
            return Err(Error::Api(format!("Service discovery failed ({})", r.status())));
        }
        let d: Disc = r.json().await?;
        let c3 = d.c3.ok_or_else(|| Error::Api("Discovery response missing c3".into()))?;
        let host = c3.grpc_host.ok_or_else(|| Error::Api("Discovery response missing host".into()))?;
        let port = c3.grpc_port.unwrap_or(443);
        // Leave out ":443" so the :authority header is just the host name, like the official app.
        let grpc_base = if port == 443 { format!("https://{host}") } else { format!("https://{host}:{port}") };
        log::info!("gRPC host: {grpc_base}");
        Ok(Session { http, grpc, grpc_base })
    }

    pub async fn vehicles(&self, tokens: &Tokens) -> Result<Vec<Vehicle>, Error> {
        let query = "query GetVDMSCars { vdms { getVehiclesInformation { vin registrationNo modelYear content { model { name } } } } }";
        let body = serde_json::json!({
            "operationName": "GetVDMSCars",
            "variables": {},
            "query": query,
            "extensions": {"clientLibrary": {"name": "apollo-kotlin", "version": "4.4.1"}}
        });
        let r = self
            .http
            .post(GRAPHQL_URL)
            .header("User-Agent", APP_UA)
            .header("X-Polestar-Force-Update-Version", "5.11.0")
            .header("X-Polestar-Locale", "US")
            .header("X-PolestarId-Authorization", format!("Bearer {}", tokens.access_token))
            .header("X-APOLLO-OPERATION-NAME", "GetVDMSCars")
            .header("X-APOLLO-REQUEST-UUID", uuid::Uuid::new_v4().to_string())
            .header("Accept", "application/graphql-response+json, application/json")
            .json(&body)
            .send()
            .await?;
        if r.status() == 401 {
            return Err(Error::NeedLogin);
        }
        let v: serde_json::Value = r.error_for_status()?.json().await?;
        if let Some(msg) = v["errors"][0]["message"].as_str() {
            return Err(Error::Api(format!("Vehicle list: {msg}")));
        }
        let cars = v["data"]["vdms"]["getVehiclesInformation"].as_array().cloned().unwrap_or_default();
        let str_of = |x: &serde_json::Value| match x {
            serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        Ok(cars
            .iter()
            .filter_map(|c| {
                Some(Vehicle {
                    vin: c["vin"].as_str()?.to_string(),
                    model: c["content"]["model"]["name"].as_str().unwrap_or("Polestar").to_string(),
                    model_year: str_of(&c["modelYear"]),
                    registration: str_of(&c["registrationNo"]),
                })
            })
            .collect())
    }

    /// One gRPC call over HTTP/2. Returns the first response message.
    async fn grpc_first(&self, tokens: &Tokens, vin: &str, method: &str, msg: Vec<u8>) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.grpc_call(tokens, vin, method, msg, 1).await?.into_iter().next())
    }

    /// Reads up to `max` messages; stops early when the server goes quiet for 2 s.
    async fn grpc_call(&self, tokens: &Tokens, vin: &str, method: &str, msg: Vec<u8>, max: usize) -> Result<Vec<Vec<u8>>, Error> {
        let mut body = Vec::with_capacity(msg.len() + 5);
        body.push(0); // not compressed
        body.extend_from_slice(&(msg.len() as u32).to_be_bytes());
        body.extend_from_slice(&msg);

        let mut r = self
            .grpc
            .post(format!("{}{}", self.grpc_base, method))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .header("user-agent", GRPC_UA)
            .header("authorization", format!("Bearer {}", tokens.access_token))
            .header("vin", vin)
            .body(body)
            .send()
            .await?;

        // A "trailers-only" error arrives as headers.
        if let Some(status) = r.headers().get("grpc-status").and_then(|v| v.to_str().ok()) {
            if status != "0" {
                let m = r.headers().get("grpc-message").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let name = method.rsplit('/').next().unwrap_or(method);
                return Err(Error::Api(match status {
                    "16" => format!("{name}: server refused the sign-in token (gRPC 16) {m}"),
                    "7" => format!("{name}: permission denied (gRPC 7) {m}"),
                    "12" => format!("{name}: not supported for this car (gRPC 12) {m}"),
                    _ => format!("{name}: gRPC status {status} {m}"),
                }));
            }
        }
        if !r.status().is_success() {
            let name = method.rsplit('/').next().unwrap_or(method);
            return Err(Error::Api(format!("{name}: HTTP {}", r.status())));
        }

        // Split the body into length-prefixed messages. Streaming methods stay
        // open, so stop after `max` messages, 12 s total, or 2 s of silence.
        let mut buf: Vec<u8> = Vec::new();
        let mut out: Vec<Vec<u8>> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        loop {
            while buf.len() >= 5 {
                let len = u32::from_be_bytes(buf[1..5].try_into().unwrap()) as usize;
                if buf.len() < 5 + len {
                    break;
                }
                out.push(buf[5..5 + len].to_vec());
                buf.drain(..5 + len);
            }
            if out.len() >= max {
                break;
            }
            let idle = if out.is_empty() { Duration::from_secs(12) } else { Duration::from_secs(2) };
            let wait = idle.min(deadline.saturating_duration_since(tokio::time::Instant::now()));
            match tokio::time::timeout(wait, r.chunk()).await {
                Ok(Ok(Some(c))) => buf.extend_from_slice(&c),
                Ok(Ok(None)) | Err(_) => break,
                Ok(Err(e)) => {
                    if out.is_empty() {
                        return Err(e.into());
                    }
                    break;
                }
            }
        }
        out.truncate(max);
        Ok(out)
    }

    /// The car's data-sharing privacy toggles, as text, e.g. "car data sharing: OFF".
    pub async fn privacy_summary(&self, tokens: &Tokens, vin: &str) -> String {
        let req = proto::encode_strings(&[(1, vin)]);
        match self.grpc_call(tokens, vin, &format!("{PRIVACY_SVC}/GetPrivacySettingsV2Stream"), req, 10).await {
            Ok(msgs) if !msgs.is_empty() => msgs
                .iter()
                .map(|m| {
                    let f = proto::decode(m);
                    let name = match f.int(1) {
                        Some(1) => "privacy mode",
                        Some(2) => "location sharing",
                        Some(3) => "car data sharing",
                        _ => "other setting",
                    };
                    // proto3 omits false, so a missing field means OFF.
                    format!("{name}: {}", if f.int(3) == Some(1) { "ON" } else { "OFF" })
                })
                .collect::<Vec<_>>()
                .join(", "),
            Ok(_) => "privacy settings: none returned".into(),
            Err(e) => format!("privacy settings unreadable ({e})"),
        }
    }

    pub async fn battery(&self, tokens: &Tokens, vin: &str) -> Result<Option<Battery>, Error> {
        // VehicleRequest { id = 1, vin = 2 }
        let req = proto::encode_strings(&[(2, vin)]);
        let Some(data) = self.grpc_first(tokens, vin, &format!("{BATTERY_SVC}/GetLatestBattery"), req).await? else {
            return Ok(None);
        };
        // GetBatteryResponse { battery = 3 }
        let Some(b) = proto::decode(&data).msg(3) else { return Ok(None) };
        Ok(Some(Battery {
            charge_pct: b.f64(2),
            range_km: b.f64(4),
            range_miles: b.f64(8),
            minutes_to_full: b.int(5),
            plugged_in: b.int(6) == Some(1),
            charging_status: b.int(7),
            power_watts: b.int(10),
            updated_unix: b.msg(1).and_then(|t| t.int(1)),
            avg_consumption: b.f64(3).filter(|v| *v > 0.0),
            avg_since_charge: b.f64(13).filter(|v| *v > 0.0),
        }))
    }

    pub async fn health(&self, tokens: &Tokens, vin: &str) -> Result<Option<Health>, Error> {
        let req = proto::encode_strings(&[(2, vin)]);
        let Some(data) = self.grpc_first(tokens, vin, &format!("{HEALTH_SVC}/GetHealth"), req).await? else {
            return Ok(None);
        };
        let Some(h) = proto::decode(&data).msg(3) else { return Ok(None) };
        let tyre = |p: u32, w: u32| Tyre { kpa: h.f64(p).filter(|v| *v > 0.0), warning: TyreWarning::from(h.int(w)) };
        Ok(Some(Health {
            low_voltage: match h.int(38) {
                Some(1) => LowVoltWarning::Ok,
                Some(2) => LowVoltWarning::TooLow,
                _ => LowVoltWarning::Unknown,
            },
            tyres: [tyre(39, 9), tyre(40, 10), tyre(41, 11), tyre(42, 12)],
            days_to_service: h.int(3),
            distance_to_service_km: h.int(4),
            washer_fluid_low: h.int(13) == Some(2),
            brake_fluid_low: matches!(h.int(6), Some(2) | Some(3)),
            updated_unix: h.msg(1).and_then(|t| t.int(1)),
        }))
    }

    /// Battery + health together. One failing doesn't hide the other.
    /// Odometer in km (the server sends metres).
    pub async fn odometer_km(&self, tokens: &Tokens, vin: &str) -> Result<Option<f64>, Error> {
        let req = proto::encode_strings(&[(2, vin)]);
        let Some(data) = self.grpc_first(tokens, vin, &format!("{ODOMETER_SVC}/GetOdometer"), req).await? else {
            return Ok(None);
        };
        Ok(proto::decode(&data).msg(3).and_then(|o| o.int(2)).filter(|m| *m > 0).map(|m| m as f64 / 1000.0))
    }

    pub async fn vitals(&self, tokens: &Tokens, vin: &str) -> Result<Vitals, Error> {
        let (b, h, o) = tokio::join!(self.battery(tokens, vin), self.health(tokens, vin), self.odometer_km(tokens, vin));
        if let Err(e) = &o {
            log::warn!("odometer: {e}");
        }
        if let (Err(eb), Err(eh)) = (&b, &h) {
            return Err(Error::Api(format!("{eb} | {eh}")));
        }
        if let Err(e) = &b {
            log::warn!("battery: {e}");
        }
        if let Err(e) = &h {
            log::warn!("health: {e}");
        }
        Ok(Vitals { battery: b.ok().flatten(), health: h.ok().flatten(), odometer_km: o.ok().flatten() })
    }
}
