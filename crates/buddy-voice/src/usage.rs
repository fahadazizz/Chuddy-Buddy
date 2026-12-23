//! How many Live connections Buddy opened today, per model. Google counts every
//! connection and every resume as a request against the daily limit (20 a day
//! for `gemini-live-1` on the free tier), so Buddy counts them itself.
//! Days are UTC days; the file is JSON in Buddy's local data folder.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
struct Day {
    date: String,
    requests: BTreeMap<String, u32>,
}

/// Today's date (UTC) as YYYY-MM-DD.
pub fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = civil(secs / 86_400);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 → (year, month, day) in the proleptic Gregorian calendar.
fn civil(days: u64) -> (i64, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn read(path: &Path, date: &str) -> Day {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Day>(&t).ok())
        .filter(|d| d.date == date)
        .unwrap_or_else(|| Day {
            date: date.to_owned(),
            requests: BTreeMap::new(),
        })
}

/// Requests counted today for `model`.
pub fn requests_today(path: &Path, model: &str) -> u32 {
    read(path, &today())
        .requests
        .get(model)
        .copied()
        .unwrap_or(0)
}

/// Counts one more request for `model` today and returns the new count.
pub fn count_request(path: &Path, model: &str) -> std::io::Result<u32> {
    count_on(path, model, &today())
}

fn count_on(path: &Path, model: &str, date: &str) -> std::io::Result<u32> {
    let mut day = read(path, date);
    let n = day.requests.entry(model.to_owned()).or_insert(0);
    *n += 1;
    let n = *n;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&day)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_right() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_810), (2026, 12, 23));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn counts_per_model_and_start_over_on_a_new_day() {
        let dir = std::env::temp_dir().join(format!("buddy-usage-{}", std::process::id()));
        let path = dir.join("usage.json");
        assert_eq!(count_on(&path, "gemini-4-live", "2026-12-23").unwrap(), 1);
        assert_eq!(count_on(&path, "gemini-4-live", "2026-12-23").unwrap(), 2);
        assert_eq!(count_on(&path, "gemini-live-1", "2026-12-23").unwrap(), 1);
        assert_eq!(count_on(&path, "gemini-4-live", "2026-12-24").unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
