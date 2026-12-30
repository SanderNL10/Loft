//! Numbers and times as words.

use std::time::{SystemTime, UNIX_EPOCH};

/// Binary units with the familiar names, three significant digits.
pub fn size(bytes: u64) -> String {
    if bytes == 1 {
        return "1 byte".into();
    }
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    // Rounds up to four digits from here on, so the next unit reads better.
    while value >= 999.5 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    let digits = if value >= 99.95 { 0 } else if value >= 9.995 { 1 } else { 2 };
    format!("{value:.digits$} {}", units[unit])
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Seconds since 1970 from a Windows FILETIME.
pub fn unix(filetime: i64) -> i64 {
    filetime / 10_000_000 - 11_644_473_600
}

pub const YEAR: i64 = 365 * 86_400;

/// "today", "3 weeks ago" or "2 years ago". Both in seconds since 1970.
pub fn ago(then: i64, now: i64) -> String {
    let days = now.saturating_sub(then).max(0) / 86_400;
    let (n, unit) = match days {
        0 => return "today".into(),
        1 => return "yesterday".into(),
        2..=13 => (days, "days"),
        14..=60 => (days / 7, "weeks"),
        61..=729 => (days * 10 / 304, "months"),
        _ => (days / 365, "years"),
    };
    format!("{n} {unit} ago")
}

/// "3 Jul 2024", or nothing for a day that does not exist.
pub fn day(year: u32, month: u32, day: u32) -> Option<String> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.get((month as usize).checked_sub(1)?)?;
    ((1..=31).contains(&day) && (1980..=9999).contains(&year)).then(|| format!("{day} {month} {year}"))
}

/// "1,204".
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 file", "1,204 files".
pub fn plural(n: u64, one: &str) -> String {
    format!("{} {one}{}", count(n), if n == 1 { "" } else { "s" })
}

/// "0:42", "12:05" or "1:42:10".
pub fn length(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

/// Text from a file, made safe to show: one line, not too long, or nothing.
pub fn clean(text: &str, most: usize) -> Option<String> {
    // Marks that turn the direction of text around can make a name look like another.
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
    let text: String = text.chars().filter(|&c| !hidden(c)).take(most).collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_well() {
        let at = |days: i64| ago(1_000_000_000 - days * 86_400, 1_000_000_000);
        assert_eq!([at(0), at(1), at(5), at(20)], ["today", "yesterday", "5 days ago", "2 weeks ago"]);
        assert_eq!((at(60), day(2024, 7, 3), day(2024, 13, 3)), ("8 weeks ago".into(), Some("3 Jul 2024".into()), None));
        assert_eq!([at(61), at(400), at(800), at(-5)], ["2 months ago", "13 months ago", "2 years ago", "today"]);
        assert_eq!([length(42), length(725), length(6130)], ["0:42", "12:05", "1:42:10"]);
        assert_eq!(ago(i64::MIN, i64::MAX).split(' ').next_back(), Some("ago"));
        assert_eq!(unix(116_444_736_000_000_000), 0);
        assert_eq!(clean(" a\u{202E}b\n ", 9), Some("ab".into()));
    }
}
