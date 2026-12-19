//! Shared helpers.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Prepare the entire record, including its terminator, for a single append.
pub(crate) fn json_line(record: &impl serde::Serialize) -> serde_json::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    Ok(line)
}

fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub fn unix_seconds() -> u64 {
    since_epoch().as_secs()
}

pub fn unix_millis() -> u64 {
    since_epoch().as_millis() as u64
}

/// `YYYY-MM-DD` in UTC for a Unix timestamp.
pub fn date_from_unix(seconds: u64) -> String {
    // Howard Hinnant's civil-from-days.
    let days = (seconds / 86_400) as i64 + 719_468;
    let era = days / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// What went wrong with a request, with its causes.
pub fn describe_error(error: &reqwest::Error) -> String {
    let mut text = if error.is_connect() {
        "could not connect".to_string()
    } else if error.is_timeout() {
        "timed out".to_string()
    } else {
        "request failed".to_string()
    };
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// A short identifier, unique enough for one machine.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let micros = since_epoch().as_micros();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{micros:x}-{:x}-{count:x}", std::process::id())
}

/// Cuts the middle out of long text, keeping the head and the tail.
/// Returns `None` when the text already fits.
pub fn truncate_middle(text: &str, max_chars: usize) -> Option<String> {
    let total = text.chars().count();
    if total <= max_chars {
        return None;
    }
    let head = max_chars / 2;
    let tail = max_chars - head;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(total - tail).collect();
    let omitted = total - head - tail;
    Some(format!(
        "{start}\n\n[... {omitted} characters omitted ...]\n\n{end}"
    ))
}

pub fn base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Workspace files historically ignore `=` anywhere and discard incomplete trailing bits.
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Strict RFC 4648 base64 decoder (ignores ASCII whitespace, rejects malformed padding/lengths).
pub fn decode_base64_strict(text: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return None;
    }
    STANDARD.decode(clean).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date_from_unix(0), "1970-01-01");
        assert_eq!(date_from_unix(951_782_400), "2000-02-29");
        assert_eq!(date_from_unix(1_795_910_400), "2026-11-29");
    }

    #[test]
    fn truncation_keeps_both_ends() {
        assert_eq!(truncate_middle("short", 10), None);
        let cut = truncate_middle(&"abcdefghij".repeat(10), 10).unwrap();
        assert!(cut.starts_with("abcde") && cut.ends_with("fghij"));
        assert!(cut.contains("90 characters omitted"));
    }

    #[test]
    fn workspace_and_mcp_base64_have_distinct_rules() {
        for text in ["Z=g\r\n=", "Zg", "Zh=="] {
            assert_eq!(decode_base64(text), Some(vec![b'f']));
            assert_eq!(decode_base64_strict(text), None);
        }
        assert_eq!(decode_base64("Zm9vA"), Some(b"foo".to_vec()));
        assert_eq!(decode_base64("Z g=="), None);
        assert_eq!(decode_base64_strict("Z g\t==\n"), Some(vec![b'f']));
        assert_eq!(decode_base64_strict("Zm9="), None);
        assert_eq!(decode_base64_strict(" \n"), None);
    }

    #[test]
    fn strict_base64_validates_padding_and_characters() {
        for text in ["a", "ab", "abc", "hello world"] {
            assert_eq!(
                decode_base64_strict(&base64(text.as_bytes())).unwrap(),
                text.as_bytes()
            );
        }
        assert!(decode_base64_strict("").is_none());
        assert!(decode_base64_strict("!!!").is_none());
        assert!(decode_base64_strict("AA=").is_none());
        assert!(decode_base64_strict("AA=A").is_none());
    }
}
