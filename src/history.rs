//! Local consumption history.
//!
//! Polestar's cloud gives only the current state, so every successful update is
//! saved as a small sample (odometer, charge %, …) on the phone. Daily distance
//! and energy are worked out from the differences between samples.

use std::io::Write;
use std::path::Path;

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};

const FILE: &str = "history.jsonl";
/// Keep a little over two months of samples.
const KEEP_SECS: i64 = 70 * 86_400;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    /// Unix seconds.
    pub t: i64,
    pub odo_km: Option<f64>,
    pub soc: Option<f64>,
    #[serde(default)]
    pub charging: bool,
}

pub fn load(dir: &Path) -> Vec<Sample> {
    let Ok(text) = std::fs::read_to_string(dir.join(FILE)) else { return Vec::new() };
    let mut v: Vec<Sample> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    v.sort_by_key(|s| s.t);
    v
}

/// Appends a sample unless it repeats the previous one; prunes old samples now and then.
pub fn append(dir: &Path, s: Sample) {
    let mut all = load(dir);
    if let Some(last) = all.last() {
        let same = last.odo_km == s.odo_km && last.soc == s.soc && last.charging == s.charging;
        // Unchanged readings: one sample per 3 hours is plenty.
        if same && s.t - last.t < 3 * 3600 {
            return;
        }
    }
    let path = dir.join(FILE);
    let cutoff = s.t - KEEP_SECS;
    if all.first().map(|f| f.t < cutoff - 86_400).unwrap_or(false) {
        all.retain(|x| x.t >= cutoff);
        all.push(s);
        let body: String = all.iter().filter_map(|x| serde_json::to_string(x).ok()).map(|l| l + "\n").collect();
        let _ = std::fs::write(path, body);
    } else if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        if let Ok(line) = serde_json::to_string(&s) {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DayStat {
    pub km: f64,
    pub kwh: f64,
}

impl DayStat {
    /// kWh per 100 km, if there was enough driving to say.
    pub fn kwh_per_100km(&self) -> Option<f64> {
        (self.km >= 1.0 && self.kwh > 0.0).then(|| self.kwh / self.km * 100.0)
    }
}

pub struct Month {
    pub year: i32,
    pub month: u32,
    pub days: Vec<DayStat>, // index 0 = day 1
    pub today: u32,
    pub samples_used: usize,
}

impl Month {
    pub fn total(&self) -> DayStat {
        self.days.iter().fold(DayStat::default(), |a, d| DayStat { km: a.km + d.km, kwh: a.kwh + d.kwh })
    }
    pub fn name(&self) -> String {
        NaiveDate::from_ymd_opt(self.year, self.month, 1).map(|d| d.format("%B %Y").to_string()).unwrap_or_default()
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(30)
}

/// Energy used between two samples, from the drop in charge (0 if it charged).
fn energy(a: &Sample, b: &Sample, capacity_kwh: f64) -> f64 {
    match (a.soc, b.soc) {
        (Some(x), Some(y)) if x > y => (x - y) / 100.0 * capacity_kwh,
        _ => 0.0,
    }
}

fn distance(a: &Sample, b: &Sample) -> f64 {
    match (a.odo_km, b.odo_km) {
        (Some(x), Some(y)) if y >= x && y - x < 2000.0 => y - x,
        _ => 0.0,
    }
}

/// Daily distance and energy for the current local month. Each change between two
/// samples is credited to the day of the later sample.
pub fn this_month(samples: &[Sample], capacity_kwh: f64, now: i64) -> Month {
    let today = Local.timestamp_opt(now, 0).single().unwrap_or_else(Local::now);
    let (y, m) = (today.year(), today.month());
    let n = days_in_month(y, m);
    let mut days = vec![DayStat::default(); n as usize];
    let mut used = 0;
    for w in samples.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let Some(when) = Local.timestamp_opt(b.t, 0).single() else { continue };
        if when.year() != y || when.month() != m {
            continue;
        }
        let d = &mut days[(when.day() - 1) as usize];
        d.km += distance(a, b);
        d.kwh += energy(a, b, capacity_kwh);
        used += 1;
    }
    Month { year: y, month: m, days, today: today.day(), samples_used: used }
}

pub struct SinceCharge {
    pub since_t: i64,
    pub km: f64,
    pub kwh: f64,
    pub pct_used: f64,
}

/// Distance and energy since the charge % last went up.
pub fn since_last_charge(samples: &[Sample], capacity_kwh: f64) -> Option<SinceCharge> {
    let last = samples.iter().rev().find(|s| s.soc.is_some())?;
    // Walk back while the charge % was the same or higher earlier, i.e. no charging
    // happened in between. Stop at a sample taken while charging.
    let mut start = last;
    for s in samples.iter().rev().filter(|s| s.t < last.t) {
        let (Some(x), Some(y)) = (s.soc, start.soc) else { continue };
        if s.charging || x + 0.5 < y {
            break;
        }
        start = s;
    }
    if std::ptr::eq(start, last) {
        return None;
    }
    let pct_used = (start.soc? - last.soc?).max(0.0);
    Some(SinceCharge {
        since_t: start.t,
        km: distance(start, last),
        kwh: pct_used / 100.0 * capacity_kwh,
        pct_used,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: i64, odo: f64, soc: f64) -> Sample {
        Sample { t, odo_km: Some(odo), soc: Some(soc), charging: false }
    }

    #[test]
    fn since_charge_stops_at_rise() {
        let v = vec![s(0, 100.0, 40.0), s(10, 100.0, 90.0), s(20, 150.0, 80.0), s(30, 200.0, 70.0)];
        let r = since_last_charge(&v, 100.0).unwrap();
        assert_eq!(r.since_t, 10);
        assert!((r.km - 100.0).abs() < 1e-9);
        assert!((r.kwh - 20.0).abs() < 1e-9);
    }

    #[test]
    fn month_buckets() {
        let now = Local::now().timestamp();
        let v = vec![s(now - 10, 1000.0, 80.0), s(now, 1050.0, 70.0)];
        let m = this_month(&v, 100.0, now);
        let t = m.total();
        assert!((t.km - 50.0).abs() < 1e-9 && (t.kwh - 10.0).abs() < 1e-9);
    }
}
