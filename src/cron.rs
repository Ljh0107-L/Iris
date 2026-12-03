//! Standard 5-field cron expression parsing and local-time schedule evaluation.
//!
//! Fields: `minute (0-59) hour (0-23) day-of-month (1-31) month (1-12) day-of-week (0-7, 0 & 7 = Sun)`.
//! Also supports common aliases (`@hourly`, `@daily`, `@weekly`, `@monthly`) and
//! 3-letter month/weekday names (`JAN`-`DEC`, `SUN`-`SAT`).

use std::time::Duration;

/// Maximum search horizon (roughly 5 years, covering leap years cleanly).
const MAX_SEARCH_SECS: i64 = 5 * 366 * 86_400;
const MAX_ITERATIONS: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minutes: u64,
    hours: u32,
    dom: u32,
    months: u16,
    dow: u8,
    dom_any: bool,
    dow_any: bool,
}

impl CronExpr {
    pub fn parse(raw: &str) -> Result<CronExpr, String> {
        let trimmed = raw.trim();
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            _ => trimmed,
        };
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "cron expression `{raw}` must have 5 fields (minute hour day-of-month month day-of-week)"
            ));
        }

        let (minutes, _) = parse_field(parts[0], 0, 59, false, parse_num)?;
        let (hours, _) = parse_field(parts[1], 0, 23, false, parse_num)?;
        let (dom, dom_any) = parse_field(parts[2], 1, 31, false, parse_num)?;
        let (months, _) = parse_field(parts[3], 1, 12, false, parse_month)?;
        let (dow, dow_any) = parse_field(parts[4], 0, 7, true, parse_dow)?;

        let expr = CronExpr {
            minutes,
            hours: hours as u32,
            dom: dom as u32,
            months: months as u16,
            dow: dow as u8,
            dom_any,
            dow_any,
        };

        // Reject impossible month/day combinations like Feb 31 when day-of-week is wildcard.
        if !expr.dom_any && expr.dow_any && !has_possible_calendar_day(expr.months, expr.dom) {
            return Err(format!(
                "cron expression `{raw}` matches no valid calendar date"
            ));
        }

        Ok(expr)
    }

    /// Returns the next matching local-time unix timestamp (in seconds) strictly
    /// after `after_unix`, aligned to the start of a minute.
    pub fn next_after(&self, after_unix: i64) -> Option<i64> {
        let limit = after_unix.saturating_add(MAX_SEARCH_SECS);
        let mut t = after_unix
            .div_euclid(60)
            .saturating_add(1)
            .saturating_mul(60);

        for _ in 0..MAX_ITERATIONS {
            if t > limit {
                return None;
            }
            let tm = local_tm(t)?;
            let month = (tm.tm_mon + 1) as u32; // 1..=12
            let day = tm.tm_mday as u32; // 1..=31
            let dow = tm.tm_wday as u32; // 0=Sun..=6=Sat
            let hour = tm.tm_hour as u32; // 0..=23
            let minute = tm.tm_min as u32; // 0..=59

            if (self.months & (1 << month)) == 0 {
                let mut next = tm;
                next.tm_mon += 1;
                next.tm_mday = 1;
                next.tm_hour = 0;
                next.tm_min = 0;
                next.tm_sec = 0;
                next.tm_isdst = -1;
                t = advance_to(t, next);
                continue;
            }

            if !self.day_matches(day, dow) {
                let mut next = tm;
                next.tm_mday += 1;
                next.tm_hour = 0;
                next.tm_min = 0;
                next.tm_sec = 0;
                next.tm_isdst = -1;
                t = advance_to(t, next);
                continue;
            }

            if (self.hours & (1 << hour)) == 0 {
                let mut next = tm;
                next.tm_hour += 1;
                next.tm_min = 0;
                next.tm_sec = 0;
                next.tm_isdst = -1;
                t = advance_to(t, next);
                continue;
            }

            if (self.minutes & (1u64 << minute)) == 0 {
                // Jump straight to the next matching minute in this hour if one exists.
                let next_min = ((minute + 1)..60).find(|m| (self.minutes & (1u64 << m)) != 0);
                let mut next = tm;
                match next_min {
                    Some(m) => next.tm_min = m as libc::c_int,
                    None => {
                        next.tm_hour += 1;
                        next.tm_min = 0;
                    }
                }
                next.tm_sec = 0;
                next.tm_isdst = -1;
                t = advance_to(t, next);
                continue;
            }

            return Some(t);
        }
        None
    }

    fn day_matches(&self, day: u32, dow: u32) -> bool {
        let dom_ok = (self.dom & (1 << day)) != 0;
        let dow_ok = (self.dow & (1 << dow)) != 0;
        match (self.dom_any, self.dow_any) {
            (true, true) => true,
            (true, false) => dow_ok,
            (false, true) => dom_ok,
            // Standard POSIX cron: when both DOM and DOW are restricted, either matches.
            (false, false) => dom_ok || dow_ok,
        }
    }
}

/// A schedule the Agent can create: a 5-field local cron expression or a simple interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Schedule {
    Cron(CronExpr),
    Interval(Duration),
}

impl Schedule {
    /// Parses `0 */4 * * *` cron expressions and intervals like `30s`, `4h`, `1d`
    /// (an optional leading `every ` is accepted).
    pub fn parse(input: &str) -> Result<Schedule, String> {
        let raw = input.trim();
        if raw.is_empty() {
            return Err("schedule is empty".into());
        }
        let stripped = raw
            .strip_prefix("every ")
            .or_else(|| raw.strip_prefix("Every "))
            .unwrap_or(raw)
            .trim();
        if let Some(duration) = parse_interval(stripped) {
            return Ok(Schedule::Interval(duration));
        }
        if stripped.starts_with('@') || stripped.split_whitespace().count() == 5 {
            return Ok(Schedule::Cron(CronExpr::parse(stripped)?));
        }
        Err(format!(
            "schedule `{raw}` must be a 5-field cron expression (e.g. `0 */4 * * *`) or an interval such as `30m`, `4h` or `1d`"
        ))
    }

    /// Next local unix timestamp (seconds) strictly after `now`.
    pub fn next_after(&self, now: i64) -> Option<i64> {
        match self {
            Schedule::Cron(expr) => expr.next_after(now),
            Schedule::Interval(duration) => Some(now + duration.as_secs() as i64),
        }
    }

    /// A short English description for the interface and tool results.
    pub fn human(&self) -> String {
        match self {
            Schedule::Cron(expr) => expr.human(),
            Schedule::Interval(duration) => format!("every {}", human_duration(*duration)),
        }
    }
}

impl CronExpr {
    fn human(&self) -> String {
        // Common readable forms; the raw expression is shown alongside in the UI.
        let minute = mask_single(self.minutes);
        let hour = mask_single(self.hours as u64);
        let all_hours = (1u32 << 24) - 1;
        if self.minutes == (1u64 << 0) && self.hours == all_hours {
            return "every hour".into();
        }
        if self.minutes == (1u64 << 0) && self.hours == (1u32 << 0) && self.dom_any && self.dow_any
        {
            return "daily at 00:00".into();
        }
        if let (Some(m), Some(h)) = (minute, hour) {
            return format!("cron at {:02}:{:02}", h, m);
        }
        "custom cron".into()
    }
}

fn mask_single(mask: u64) -> Option<u32> {
    if mask.count_ones() == 1 {
        Some(mask.trailing_zeros())
    } else {
        None
    }
}

/// Parses `90s`, `30m`, `4h`, `1d` (and plain seconds as a bare integer).
pub fn parse_interval(text: &str) -> Option<Duration> {
    let text = text.trim();
    if let Ok(secs) = text.parse::<u64>() {
        return (secs > 0).then_some(Duration::from_secs(secs));
    }
    let (last_idx, _) = text.char_indices().next_back()?;
    let (number, unit) = text.split_at(last_idx);
    let value: u64 = number.parse().ok()?;
    if value == 0 {
        return None;
    }
    let secs = match unit {
        "s" => value,
        "m" => value * 60,
        "h" => value * 3600,
        "d" => value * 86_400,
        _ => return None,
    };
    Some(Duration::from_secs(secs))
}

fn human_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs.is_multiple_of(86_400) {
        let d = secs / 86_400;
        return format!("{d} day{}", if d == 1 { "" } else { "s" });
    }
    if secs.is_multiple_of(3600) {
        let h = secs / 3600;
        return format!("{h} hour{}", if h == 1 { "" } else { "s" });
    }
    if secs.is_multiple_of(60) {
        let m = secs / 60;
        return format!("{m} minute{}", if m == 1 { "" } else { "s" });
    }
    format!("{secs} second{}", if secs == 1 { "" } else { "s" })
}

/// Formats a unix timestamp (seconds) in the machine's local timezone as `YYYY-MM-DD HH:MM`.
pub fn format_local(unix_secs: i64) -> String {
    match local_tm(unix_secs) {
        Some(tm) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min
        ),
        None => unix_secs.to_string(),
    }
}

/// Formats a unix timestamp (seconds) in the machine's local timezone as `HH:MM`.
pub fn format_local_time(unix_secs: i64) -> String {
    match local_tm(unix_secs) {
        Some(tm) => format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
        None => String::new(),
    }
}

/// Returns the scheduler host's UTC offset at `unix_secs`, e.g. `GMT+8:00` or `GMT-8:00`.
pub fn local_tz_offset(unix_secs: i64) -> String {
    match local_tm(unix_secs) {
        Some(tm) => {
            let secs = tm.tm_gmtoff;
            let sign = if secs >= 0 { '+' } else { '-' };
            let abs = secs.unsigned_abs();
            let hours = abs / 3600;
            let mins = (abs % 3600) / 60;
            format!("GMT{sign}{hours}:{mins:02}")
        }
        None => "GMT+0:00".into(),
    }
}

#[allow(deprecated)]
fn local_tm(unix_secs: i64) -> Option<libc::tm> {
    let raw = unix_secs as libc::time_t;
    let mut out: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&raw, &mut out) };
    (!ptr.is_null()).then_some(out)
}

/// Converts `next` via `mktime`, guaranteeing strict forward progress even
/// across DST fallback transitions.
fn advance_to(current: i64, mut next: libc::tm) -> i64 {
    let candidate = unsafe { libc::mktime(&mut next) } as i64;
    if candidate > current {
        candidate
    } else {
        current + 60
    }
}

fn has_possible_calendar_day(months: u16, dom: u32) -> bool {
    const MAX_DAYS: [u32; 13] = [0, 31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    for m in 1..=12u32 {
        if (months & (1 << m)) == 0 {
            continue;
        }
        for d in 1..=MAX_DAYS[m as usize] {
            if (dom & (1 << d)) != 0 {
                return true;
            }
        }
    }
    false
}

fn parse_field(
    field: &str,
    min: u32,
    max: u32,
    wrap_seven: bool,
    parse_atom: fn(&str) -> Option<u32>,
) -> Result<(u64, bool), String> {
    if field.is_empty() {
        return Err("empty cron field".into());
    }
    let any = field == "*";
    let mut mask = 0u64;
    for part in field.split(',') {
        if part.is_empty() {
            return Err(format!("invalid cron field `{field}`"));
        }
        let (range_str, step) = match part.split_once('/') {
            Some((r, s)) => {
                let step = s
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("invalid step `{s}` in `{field}`"))?;
                (r, step)
            }
            None => (part, 1),
        };
        let (start, end) = if range_str == "*" {
            (min, max)
        } else if let Some((a, b)) = range_str.split_once('-') {
            let a = parse_atom(a).ok_or_else(|| format!("invalid value `{a}` in `{field}`"))?;
            let b = parse_atom(b).ok_or_else(|| format!("invalid value `{b}` in `{field}`"))?;
            if a < min || a > max || b < min || b > max || a > b {
                return Err(format!("range `{range_str}` out of bounds ({min}-{max})"));
            }
            (a, b)
        } else {
            let v = parse_atom(range_str)
                .ok_or_else(|| format!("invalid value `{range_str}` in `{field}`"))?;
            if v < min || v > max {
                return Err(format!("value `{v}` out of bounds ({min}-{max})"));
            }
            if part.contains('/') { (v, max) } else { (v, v) }
        };
        let mut v = start;
        while v <= end {
            let bit = if wrap_seven && v == 7 { 0 } else { v };
            mask |= 1u64 << bit;
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }
    if mask == 0 {
        return Err(format!("cron field `{field}` matched no values"));
    }
    Ok((mask, any))
}

fn parse_num(s: &str) -> Option<u32> {
    s.parse::<u32>().ok()
}

fn parse_month(s: &str) -> Option<u32> {
    parse_num(s).or_else(|| match s.to_ascii_uppercase().as_str() {
        "JAN" => Some(1),
        "FEB" => Some(2),
        "MAR" => Some(3),
        "APR" => Some(4),
        "MAY" => Some(5),
        "JUN" => Some(6),
        "JUL" => Some(7),
        "AUG" => Some(8),
        "SEP" => Some(9),
        "OCT" => Some(10),
        "NOV" => Some(11),
        "DEC" => Some(12),
        _ => None,
    })
}

fn parse_dow(s: &str) -> Option<u32> {
    parse_num(s).or_else(|| match s.to_ascii_uppercase().as_str() {
        "SUN" => Some(0),
        "MON" => Some(1),
        "TUE" => Some(2),
        "WED" => Some(3),
        "THU" => Some(4),
        "FRI" => Some(5),
        "SAT" => Some(6),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_local(year: i32, month: i32, day: i32, hour: i32, min: i32, sec: i32) -> i64 {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = year - 1900;
        tm.tm_mon = month - 1;
        tm.tm_mday = day;
        tm.tm_hour = hour;
        tm.tm_min = min;
        tm.tm_sec = sec;
        tm.tm_isdst = -1;
        unsafe { libc::mktime(&mut tm) as i64 }
    }

    #[test]
    fn parses_standard_and_alias_cron_expressions() {
        assert!(CronExpr::parse("0 */4 * * *").is_ok());
        assert!(CronExpr::parse("30 9 * * MON-FRI").is_ok());
        assert!(CronExpr::parse("0 0 1 JAN,JUL 7").is_ok());
        assert!(CronExpr::parse("@hourly").is_ok());
        assert!(CronExpr::parse("@daily").is_ok());
        assert!(CronExpr::parse("0 0 31 2 *").is_err());
        assert!(CronExpr::parse("* * *").is_err());
        assert!(CronExpr::parse("60 * * * *").is_err());
        assert!(CronExpr::parse("*/0 * * * *").is_err());
    }

    #[test]
    fn computes_next_every_four_hours_in_local_time() {
        let expr = CronExpr::parse("0 */4 * * *").unwrap();
        let base = mk_local(2026, 6, 15, 10, 15, 30);
        let next = expr.next_after(base).unwrap();
        assert_eq!(format_local(next), "2026-06-15 12:00");
        let after = expr.next_after(next).unwrap();
        assert_eq!(format_local(after), "2026-06-15 16:00");
    }

    #[test]
    fn computes_next_weekday_and_leap_day() {
        // 2026-06-12 is Friday; next MON-FRI 09:30 after Friday 10:00 is Monday 2026-06-15 09:30.
        let expr = CronExpr::parse("30 9 * * 1-5").unwrap();
        let fri = mk_local(2026, 6, 12, 10, 0, 0);
        assert_eq!(
            format_local(expr.next_after(fri).unwrap()),
            "2026-06-15 09:30"
        );

        // Leap day: Feb 29 jumps from 2026 to 2028.
        let leap = CronExpr::parse("0 8 29 2 *").unwrap();
        let start = mk_local(2026, 3, 1, 0, 0, 0);
        assert_eq!(
            format_local(leap.next_after(start).unwrap()),
            "2028-02-29 08:00"
        );
    }

    #[test]
    fn parses_intervals_and_describes_them() {
        assert_eq!(
            Schedule::parse("4h").unwrap(),
            Schedule::Interval(Duration::from_secs(4 * 3600))
        );
        assert_eq!(
            Schedule::parse("every 30m").unwrap(),
            Schedule::Interval(Duration::from_secs(1800))
        );
        assert_eq!(
            Schedule::parse("1d").unwrap(),
            Schedule::Interval(Duration::from_secs(86_400))
        );
        assert!(Schedule::parse("bogus").is_err());
        let s = Schedule::parse("2s").unwrap();
        let now = mk_local(2026, 6, 15, 10, 0, 0);
        assert_eq!(s.next_after(now), Some(now + 2));
        assert_eq!(s.human(), "every 2 seconds");
        assert_eq!(
            Schedule::parse("0 9 * * *").unwrap().human(),
            "cron at 09:00"
        );
        assert_eq!(Schedule::parse("@hourly").unwrap().human(), "every hour");
        // Non-ASCII inputs must return Err cleanly without panicking on UTF-8 boundaries.
        for bad in ["", "每4h", "30分", "小时", "0h"] {
            assert!(Schedule::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn posix_or_semantics_when_both_dom_and_dow_are_specified() {
        // 15th of the month OR Sunday at 09:00.
        // 2026-06-13 is Saturday -> 2026-06-14 is Sunday (matches DOW) -> 2026-06-15 matches DOM.
        let expr = CronExpr::parse("0 9 15 * 7").unwrap();
        let sat = mk_local(2026, 6, 13, 10, 0, 0);
        let first = expr.next_after(sat).unwrap();
        assert_eq!(format_local(first), "2026-06-14 09:00");
        let second = expr.next_after(first).unwrap();
        assert_eq!(format_local(second), "2026-06-15 09:00");
        assert_eq!(format_local_time(first), "09:00");
        let tz = local_tz_offset(first);
        assert!(tz.starts_with("GMT+") || tz.starts_with("GMT-"), "{tz}");
        assert!(tz.contains(':'), "{tz}");
    }
}
