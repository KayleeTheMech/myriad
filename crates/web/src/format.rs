//! Numbers, dates, sizes and durations as short text.

/// 1,284 / 12.9K / 4.2M.
pub(crate) fn compact(value: u64) -> String {
    match value {
        0..10_000 => {
            let digits = value.to_string();
            let mut out = String::new();
            for (i, digit) in digits.chars().enumerate() {
                if i > 0 && (digits.len() - i).is_multiple_of(3) {
                    out.push(',');
                }
                out.push(digit);
            }
            out
        }
        10_000..1_000_000 => format!("{:.1}K", value as f64 / 1_000.0),
        _ => format!("{:.1}M", value as f64 / 1_000_000.0),
    }
}

/// 512 B / 3.4 KiB / 12.0 MiB / 1.2 GiB.
pub(crate) fn bytes_text(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", value / KIB),
        1_048_576..1_073_741_824 => format!("{:.1} MiB", value / KIB / KIB),
        _ => format!("{:.1} GiB", value / KIB / KIB / KIB),
    }
}

/// Days since the Unix epoch as `YYYY-MM-DD` (proleptic Gregorian calendar).
pub(crate) fn day_text(day: u32) -> String {
    let z = i64::from(day) + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{date:02}")
}

/// `2026-10-28 00:12 UTC`.
pub(crate) fn utc_text(secs: u64) -> String {
    let day = u32::try_from(secs / 86_400).unwrap_or(u32::MAX);
    let minute = secs % 86_400 / 60;
    format!(
        "{} {:02}:{:02} UTC",
        day_text(day),
        minute / 60,
        minute % 60
    )
}

/// 42 s / 5 min / 3 h / 2 d, rounded down.
pub(crate) fn span(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3_600 => format!("{} min", secs / 60),
        3_600..86_400 => format!("{} h", secs / 3_600),
        _ => format!("{} d", secs / 86_400),
    }
}

/// "2 min ago".
pub(crate) fn ago(now: u64, at: u64) -> String {
    format!("{} ago", span(now.saturating_sub(at)))
}

/// "in 5 min", or "due" once `at` has passed.
pub(crate) fn until(now: u64, at: u64) -> String {
    if at > now {
        format!("in {}", span(at - now))
    } else {
        "due".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_become_dates() {
        assert_eq!(day_text(0), "1970-01-01");
        assert_eq!(day_text(20_000), "2024-10-04");
        assert_eq!(day_text(11_016), "2000-02-29");
    }

    #[test]
    fn bytes_and_times_read_as_short_text() {
        assert_eq!(bytes_text(0), "0 B");
        assert_eq!(bytes_text(1023), "1023 B");
        assert_eq!(bytes_text(1536), "1.5 KiB");
        assert_eq!(bytes_text(12 * 1_048_576), "12.0 MiB");
        assert_eq!(bytes_text(3 * 1_073_741_824 / 2), "1.5 GiB");
        assert_eq!(utc_text(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_text(1_761_609_540), "2025-10-27 23:59 UTC");
        assert_eq!(until(100, 160), "in 1 min");
        assert_eq!(until(100, 100), "due");
    }

    #[test]
    fn spans_round_down_to_one_unit() {
        assert_eq!(span(0), "0 s");
        assert_eq!(span(59), "59 s");
        assert_eq!(span(61), "1 min");
        assert_eq!(span(7_300), "2 h");
        assert_eq!(span(3 * 86_400 + 5), "3 d");
        assert_eq!(ago(100, 200), "0 s ago");
    }
}
