//! Local dates without a time zone crate: the offset comes from `date`, and
//! days are counted with Howard Hinnant's civil-date algorithms.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Seconds east of UTC, from `date`. std has no time zone support.
pub fn local_utc_offset() -> i64 {
    let out = Command::new("date").arg("+%z").output().ok();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    parse_offset(&text).unwrap_or(0)
}

/// `-0500` or `-05:00` -> -18000
fn parse_offset(s: &str) -> Option<i64> {
    let sign = match s.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let digits: String = s[1..].chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 {
        return None;
    }
    let h: i64 = digits[..2].parse().ok()?;
    let m: i64 = digits[2..].parse().ok()?;
    Some(sign * (h * 3600 + m * 60))
}

/// Days since 1970-01-01 in local time.
pub fn local_day(t: u64, utc_offset: i64) -> i64 {
    (t as i64 + utc_offset).div_euclid(86400)
}

pub fn local_midnight(now: u64, utc_offset: i64) -> u64 {
    (local_day(now, utc_offset) * 86400 - utc_offset) as u64
}

/// `Nov 5`
pub fn date(t: u64, utc_offset: i64) -> String {
    let (_, m, d) = civil_from_days(local_day(t, utc_offset));
    format!("{} {d}", MONTHS[(m - 1).clamp(0, 11) as usize])
}

/// `14:05`
pub fn time_of_day(t: u64, utc_offset: i64) -> String {
    let secs = (t as i64 + utc_offset).rem_euclid(86400);
    format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// `2026-11-15T17:10:12.000Z` or `2026-11-09T14:52:24-05:00` -> Unix seconds.
pub fn parse_ts(s: &str) -> Option<u64> {
    if s.len() < 19 || s.as_bytes()[10] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = if rest.is_empty() || rest == "Z" { 0 } else { parse_offset(rest)? };
    let t = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec - offset;
    u64::try_from(t).ok()
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The inverse of `days_from_civil`: (year, month, day).
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(parse_ts("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_ts("2026-11-09T19:52:24+00:00"), Some(1_794_253_944));
        assert_eq!(parse_ts("2026-11-09T14:52:24-05:00"), Some(1_794_253_944));
        assert_eq!(parse_ts("2026-11-09T19:52:24Z"), Some(1_794_253_944));
        assert_eq!(parse_ts("2026-11-09T19:52:24.000Z"), Some(1_794_253_944));
        assert_eq!(parse_ts("yesterday"), None);
        // 2026-11-09 19:52 UTC is 14:52 in New York; midnight there is 05:00 UTC.
        let ny = -5 * 3600;
        assert_eq!(local_midnight(1_794_253_944, ny), parse_ts("2026-11-09T05:00:00Z").unwrap());
        assert_eq!(date(1_794_253_944, ny), "Nov 9");
        assert_eq!(time_of_day(1_794_253_944, ny), "14:52");
        for n in [-1, 0, 59, 60, 365, 20_401, 20_766] {
            let (y, m, d) = civil_from_days(n);
            assert_eq!(days_from_civil(y, m, d), n);
        }
        assert_eq!(civil_from_days(days_from_civil(2026, 2, 28) + 1), (2026, 3, 1));
    }
}
