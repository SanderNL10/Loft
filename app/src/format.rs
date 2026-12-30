//! Sizes, counts, dates and short texts as the interface shows them.

pub use loft_core::text::{count, plural, size};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

pub fn percent(share: f32) -> String {
    match share {
        s if s > 0.0 && s < 0.001 => "<0.1%".into(),
        s if s >= 0.9995 => "100%".into(),
        s => format!("{:.1}%", s * 100.0),
    }
}

pub fn seconds(secs: f64) -> String {
    // "0.0 seconds" reads like nothing happened.
    match secs.max(0.1) {
        s if s < 9.95 => format!("{s:.1} seconds"),
        s if s < 120.0 => format!("{s:.0} seconds"),
        s => format!("{:.0} minutes", s / 60.0),
    }
}

/// "12 Dec 2026" in local time from a Windows FILETIME, empty when unknown.
pub fn date(filetime: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    if filetime <= 0 {
        return String::new();
    }
    let time = FILETIME { dwLowDateTime: filetime as u32, dwHighDateTime: (filetime >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let ok = unsafe {
        FileTimeToSystemTime(&time, &mut utc).is_ok() && SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_ok()
    };
    match MONTHS.get(usize::from(local.wMonth).wrapping_sub(1)) {
        Some(month) if ok => format!("{} {month} {}", local.wDay, local.wYear),
        _ => String::new(),
    }
}

/// "45 minutes", "23 hours" or "6 days", rounded up.
pub fn span(seconds: u64) -> String {
    match seconds {
        s if s <= 3600 => plural(s.div_ceil(60).max(1), "minute"),
        s if s <= 48 * 3600 => plural(s.div_ceil(3600), "hour"),
        s => plural(s.div_ceil(24 * 3600), "day"),
    }
}

/// "0:42" or "12:05".
pub fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_have_three_digits() {
        assert_eq!(size(0), "0 bytes");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(999), "999 bytes");
        assert_eq!(size(1000), "0.98 KB");
        assert_eq!(size(512 << 20), "512 MB");
        assert_eq!(size((84.2 * (1u64 << 30) as f64) as u64), "84.2 GB");
        assert_eq!(size(1 << 30), "1.00 GB");
        assert_eq!(size((1u64 << 30) - 1), "1.00 GB");
        assert_eq!(size(292 << 30), "292 GB");
        assert_eq!(size(u64::MAX), "16.0 EB");
    }

    #[test]
    fn counts_and_plurals() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_204_332), "1,204,332");
        assert_eq!(plural(1, "file"), "1 file");
        assert_eq!(plural(2000, "file"), "2,000 files");
    }

    #[test]
    fn dates_and_shares() {
        // 15 June 2026, noon UTC: the same day in every time zone.
        assert_eq!(date(134_260_128_000_000_000), "15 Jun 2026");
        assert_eq!(date(0), "");
        assert_eq!(date(i64::MAX), "");
        assert_eq!(percent(0.0), "0.0%");
        assert_eq!(percent(0.000_01), "<0.1%");
        assert_eq!(percent(0.621), "62.1%");
        assert_eq!(seconds(2.44), "2.4 seconds");
        assert_eq!(seconds(0.001), "0.1 seconds");
        assert_eq!(seconds(12.3), "12 seconds");
    }
}
