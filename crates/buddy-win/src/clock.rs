//! The PC's local time: now, with the UTC offset in force now (daylight
//! saving included) and the time zone's name.

use std::time::{SystemTime, UNIX_EPOCH};

use buddy_core::clock::LocalTime;
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

/// TIME_ZONE_ID_STANDARD / TIME_ZONE_ID_DAYLIGHT (winnt.h).
const STANDARD: u32 = 1;
const DAYLIGHT: u32 = 2;

/// Now, in the PC's time zone, and that zone's name as Windows gives it
/// (e.g. "Pakistan Standard Time").
pub fn now() -> (LocalTime, String) {
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let mut tz = TIME_ZONE_INFORMATION::default();
    // SAFETY: fills the struct we own.
    let which = unsafe { GetTimeZoneInformation(&mut tz) };
    // Bias is UTC minus local, in minutes.
    let (extra, name) = match which {
        DAYLIGHT => (tz.DaylightBias, &tz.DaylightName[..]),
        STANDARD => (tz.StandardBias, &tz.StandardName[..]),
        _ => (0, &tz.StandardName[..]),
    };
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    (
        LocalTime {
            unix_ms,
            offset_minutes: -(tz.Bias + extra),
        },
        String::from_utf16_lossy(&name[..len]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_is_now_and_the_offset_is_a_real_one() {
        let (t, zone) = now();
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        assert!((unix.as_millis() as i64 - t.unix_ms).abs() < 1000);
        // Real offsets run from UTC-12 to UTC+14, in quarter hours.
        assert!(
            (-720..=840).contains(&t.offset_minutes),
            "{}",
            t.offset_minutes
        );
        assert_eq!(t.offset_minutes % 15, 0);
        assert!(!zone.is_empty());
        println!("{} ({zone})", t.rfc3339());
    }
}
