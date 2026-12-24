//! Jellyfin's time units into the common model's.
//!
//! Jellyfin measures durations and positions in .NET ticks (100 ns), and stamps dates as ISO-8601
//! (`2010-07-16T00:00:00.0000000Z`). The common model holds milliseconds, unix seconds and the
//! `YYYY-MM-DD` date Plex sends as `originallyAvailableAt`.

/// Ticks per millisecond.
pub const TICKS_PER_MS: i64 = 10_000;

/// Ticks into milliseconds, truncating; a missing or negative value is 0.
pub fn ticks_to_ms(ticks: Option<i64>) -> i64 {
    ticks.map_or(0, |t| (t / TICKS_PER_MS).max(0))
}

/// Milliseconds into ticks, for the requests that take a position (`/Sessions/Playing/Progress`).
pub fn ms_to_ticks(ms: i64) -> i64 {
    ms.max(0).saturating_mul(TICKS_PER_MS)
}

/// The `YYYY-MM-DD` date a release, birth or death stamp means, or `""` when it can't be read.
///
/// Jellyfin keeps such a date as midnight in the server's zone and sends it in UTC, so east of UTC
/// it falls on the evening before (16 July at UTC+2 is `2010-07-15T22:00:00Z`). The time of day says
/// which midnight is meant, so neither end's zone is needed: from 11:00 it is the one that ends the
/// day (UTC+13, the easternmost zone read, to UTC), before that the one that began it (UTC to Hawaii,
/// UTC-10:30 until 1947). The server counts every zone, a past one included, in whole minutes; a time
/// with seconds is a real moment (a file's own creation time) and keeps the day it is stamped with.
pub fn calendar_date(stamp: &str) -> String {
    const MINUTE_MS: i64 = 60 * 1000;
    const EASTMOST_ZONE_SECS: i64 = 13 * 3600;
    match iso_to_unix_ms(stamp) {
        Some(ms) if ms % MINUTE_MS == 0 => iso_date(&unix_to_iso(ms / 1000 + EASTMOST_ZONE_SECS)),
        _ => iso_date(stamp),
    }
}

/// The `YYYY-MM-DD` date at the front of an ISO-8601 stamp, or `""` when it doesn't start with one.
fn iso_date(stamp: &str) -> String {
    let b = stamp.as_bytes();
    let shaped = b.len() >= 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..10].iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if shaped { stamp[..10].to_string() } else { String::new() }
}

/// An ISO-8601 UTC stamp (`YYYY-MM-DDTHH:MM:SS[.fffffff]Z`) into unix seconds, or 0 when it can't
/// be read. Jellyfin always sends UTC with a `Z`; an explicit offset is honoured as well.
pub fn iso_to_unix(stamp: &str) -> i64 {
    iso_to_unix_ms(stamp).map_or(0, |ms| ms.div_euclid(1000))
}

/// [`iso_to_unix`] to the millisecond (SyncPlay's command times), or `None` when it can't be read.
/// Fractional digits past the third are cut.
pub fn iso_to_unix_ms(stamp: &str) -> Option<i64> {
    fn num(s: &str) -> Option<i64> {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
    let parse = || -> Option<i64> {
        if stamp.len() < 19 || iso_date(stamp).is_empty() {
            return None;
        }
        let (y, mo, d) = (num(stamp.get(0..4)?)?, num(stamp.get(5..7)?)?, num(stamp.get(8..10)?)?);
        let sep = stamp.as_bytes()[10];
        if sep != b'T' && sep != b' ' {
            return None;
        }
        let (h, mi, s) = (num(stamp.get(11..13)?)?, num(stamp.get(14..16)?)?, num(stamp.get(17..19)?)?);
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
            return None;
        }
        // Any fractional seconds, then the zone: `Z`, nothing, or `+HH:MM` / `-HH:MM`.
        let after = stamp.get(19..)?;
        let digits = after.strip_prefix('.').map_or("", |f| &f[..f.bytes().take_while(u8::is_ascii_digit).count()]);
        let ms = digits.bytes().chain(std::iter::repeat(b'0')).take(3).fold(0, |ms, c| ms * 10 + i64::from(c - b'0'));
        let rest = after.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
        let offset = match rest.as_bytes().first() {
            None | Some(b'Z') | Some(b'z') => 0,
            Some(&sign @ (b'+' | b'-')) if rest.len() >= 6 => {
                let o = num(rest.get(1..3)?)? * 3600 + num(rest.get(4..6)?)? * 60;
                if sign == b'+' { o } else { -o }
            }
            _ => return None,
        };
        Some((days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s - offset) * 1000 + ms)
    };
    parse()
}

/// Unix seconds into the ISO-8601 UTC stamp Jellyfin's date filters take (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn unix_to_iso(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Unix milliseconds into the ISO-8601 UTC stamp SyncPlay's reports carry (`YYYY-MM-DDTHH:MM:SS.fffZ`).
pub fn unix_ms_to_iso(ms: i64) -> String {
    let whole = unix_to_iso(ms.div_euclid(1000));
    format!("{}.{:03}Z", whole.trim_end_matches('Z'), ms.rem_euclid(1000))
}

/// The proleptic Gregorian date `days` after 1970-01-01, the inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_seconds_round_trip_through_an_iso_stamp() {
        for secs in [0, 951_782_400, 1_764_151_200, 4_107_542_399, -86_401] {
            let stamp = unix_to_iso(secs);
            assert_eq!(iso_to_unix(&stamp), secs, "{stamp}");
        }
        assert_eq!(unix_to_iso(1_764_151_200), "2025-11-26T10:00:00Z");
        assert_eq!(unix_to_iso(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn milliseconds_round_trip_through_an_iso_stamp() {
        for ms in [0, 1_791_929_672_123, 951_782_400_005, -1] {
            assert_eq!(iso_to_unix_ms(&unix_ms_to_iso(ms)), Some(ms), "{ms}");
        }
        assert_eq!(unix_ms_to_iso(1_764_151_200_045), "2025-11-26T10:00:00.045Z");
        assert_eq!(iso_to_unix_ms("2026-10-13T22:14:32.1234567Z"), Some(1_791_929_672_123));
        assert_eq!(iso_to_unix_ms("2026-10-13T22:14:32.5Z"), Some(1_791_929_672_500));
        assert_eq!(iso_to_unix_ms("2026-10-13T22:14:32Z"), Some(1_791_929_672_000));
        assert_eq!(iso_to_unix_ms("not a date"), None);
    }

    #[test]
    fn ticks_round_trip_through_milliseconds() {
        assert_eq!(ticks_to_ms(Some(72_000_000_000)), 7_200_000); // 2 h
        assert_eq!(ticks_to_ms(None), 0);
        assert_eq!(ticks_to_ms(Some(-5)), 0);
        assert_eq!(ms_to_ticks(7_200_000), 72_000_000_000);
        assert_eq!(ms_to_ticks(-1), 0);
    }

    #[test]
    fn calendar_date_is_the_date_the_servers_midnight_begins() {
        for (stamp, zone) in [
            ("2010-07-16T00:00:00.0000000Z", "UTC"),
            ("2010-07-15T23:00:00.0000000Z", "+1"),
            ("2010-07-15T22:00:00.0000000Z", "+2"),
            ("2010-07-15T18:30:00.0000000Z", "+5:30"),
            ("2010-07-15T12:00:00.0000000Z", "+12"),
            ("2010-07-15T11:00:00.0000000Z", "+13"),
            ("2010-07-16T05:00:00.0000000Z", "-5"),
            ("2010-07-16T10:30:00.0000000Z", "-10:30"),
            ("2010-07-16T00:00:00+02:00", "+2, written with its offset"),
            ("2010-07-16", "no time"),
        ] {
            assert_eq!(calendar_date(stamp), "2010-07-16", "{zone}");
        }
        assert_eq!(calendar_date("1999-12-31T22:00:00.0000000Z"), "2000-01-01", "across a year");
        assert_eq!(calendar_date("1933-02-28T23:00:00.0000000Z"), "1933-03-01", "before 1970");
        assert_eq!(calendar_date("1905-02-28T23:51:00.0000000Z"), "1905-03-01", "Paris at +0:09");
    }

    #[test]
    fn calendar_date_of_a_moment_is_the_day_it_was_stamped() {
        assert_eq!(calendar_date("2010-07-16T18:42:07.0000000Z"), "2010-07-16");
        assert_eq!(calendar_date("16/07/2010"), "");
        assert_eq!(calendar_date(""), "");
    }

    #[test]
    fn iso_to_unix_reads_jellyfin_stamps() {
        assert_eq!(iso_to_unix("1970-01-01T00:00:00Z"), 0);
        assert_eq!(iso_to_unix("2026-10-13T22:14:32.1234567Z"), 1_791_929_672);
        assert_eq!(iso_to_unix("2000-02-29T12:00:00Z"), 951_825_600);
        assert_eq!(iso_to_unix("2026-10-13T23:14:32+01:00"), 1_791_929_672);
        assert_eq!(iso_to_unix("2026-10-13T22:14:32"), 1_791_929_672);
        assert_eq!(iso_to_unix("0001-01-01T00:00:00.0000000Z"), -62_135_596_800);
        assert_eq!(iso_to_unix("not a date"), 0);
        assert_eq!(iso_to_unix("2026-13-01T00:00:00Z"), 0);
        assert_eq!(iso_to_unix("2026-10-13T1\u{e9}:00:00Z"), 0, "a non-ASCII time is unreadable, not a panic");
        assert_eq!(iso_to_unix("2026-10-13T12:00:00+0\u{e9}:00"), 0);
    }
}
