//! What can be retried, and how long to wait.

use std::time::Duration;

use crate::config::Limits;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Worth sending again.
    Transient,
    /// Sending again would fail the same way.
    Fatal,
    /// The request does not fit the context window.
    Overflow,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderError {
    pub kind: ErrorKind,
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl ProviderError {
    pub fn mentions_output_limit(&self) -> bool {
        let lower = self.message.to_ascii_lowercase();
        [
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "maxoutputtokens",
            "decode",
        ]
        .iter()
        .any(|key| lower.contains(key))
    }

    pub fn transient(message: impl Into<String>) -> Self {
        ProviderError {
            kind: ErrorKind::Transient,
            message: message.into(),
            retry_after: None,
        }
    }

    pub fn fatal(message: impl Into<String>) -> Self {
        ProviderError {
            kind: ErrorKind::Fatal,
            message: message.into(),
            retry_after: None,
        }
    }

    pub fn from_send(error: &reqwest::Error, description: String) -> Self {
        let certificate = description.to_ascii_lowercase().contains("certificate");
        if error.is_builder() || certificate {
            ProviderError::fatal(description)
        } else {
            ProviderError::transient(description)
        }
    }

    pub fn from_status(
        status: u16,
        body: &str,
        retry_after: Option<Duration>,
        should_retry: Option<bool>,
    ) -> Self {
        let lower = body.to_ascii_lowercase();
        let mut shown = body.trim().to_string();
        if let Some((end, _)) = shown.char_indices().nth(600) {
            shown.truncate(end);
        }
        let message = format!("HTTP {status}: {shown}");
        let kind = if is_overflow(&lower) {
            ErrorKind::Overflow
        } else if is_quota(&lower) {
            ErrorKind::Fatal
        } else {
            let retry = should_retry
                .unwrap_or(matches!(status, 408 | 409 | 429) || (500..600).contains(&status));
            if retry {
                ErrorKind::Transient
            } else {
                ErrorKind::Fatal
            }
        };
        ProviderError {
            kind,
            message,
            retry_after,
        }
    }

    /// An error reported inside a stream that had already started.
    pub fn from_stream(code: &str, message: &str) -> Self {
        let text = format!("{code}: {message}");
        let lower = text.to_ascii_lowercase();
        let kind = if is_overflow(&lower) {
            ErrorKind::Overflow
        } else if is_quota(&lower) || is_permanent(&lower) {
            ErrorKind::Fatal
        } else {
            ErrorKind::Transient
        };
        ProviderError {
            kind,
            message: text,
            retry_after: None,
        }
    }
}

fn is_overflow(lower: &str) -> bool {
    if lower.contains("prefill")
        && lower.contains("decode")
        && (lower.contains("context") || lower.contains("exceed") || lower.contains('>'))
    {
        return true;
    }
    [
        "prompt is too long",
        "context_length_exceeded",
        "maximum context length",
        "exceed context limit",
        "exceeds the context window",
        "input token count",
        "context window exceeded",
        "context length exceeded",
        "context_window_exceeded",
        "exceeds context limit",
        "exceeds the maximum number of tokens",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Limits that waiting a few seconds does not lift. Some arrive as 429.
fn is_quota(lower: &str) -> bool {
    [
        "insufficient_quota",
        "billing_error",
        "billing hard limit",
        "spend limit",
        "spend cap",
        "spend_limit",
        "usage limit reached",
        "credit balance is too low",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_permanent(lower: &str) -> bool {
    [
        "invalid_request",
        "invalid_argument",
        "authentication",
        "permission",
        "invalid_api_key",
        "not_found",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// How long to wait before retry number `attempt` (from 1).
pub fn delay(limits: &Limits, attempt: u32, error: &ProviderError) -> Duration {
    if let Some(asked) = error.retry_after {
        return asked;
    }
    let factor = 1u64 << attempt.saturating_sub(1).min(20);
    Duration::from_millis(
        limits
            .retry_base_ms
            .saturating_mul(factor)
            .min(limits.retry_max_ms),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(status: u16, body: &str) -> ErrorKind {
        ProviderError::from_status(status, body, None, None).kind
    }

    #[test]
    fn classification() {
        assert_eq!(kind(529, "overloaded_error"), ErrorKind::Transient);
        assert_eq!(kind(429, "rate_limit_error"), ErrorKind::Transient);
        assert_eq!(kind(429, "insufficient_quota"), ErrorKind::Fatal);
        assert_eq!(kind(400, "bad field"), ErrorKind::Fatal);
        assert_eq!(kind(401, "no"), ErrorKind::Fatal);
        assert_eq!(kind(400, "prompt is too long: 9 > 8"), ErrorKind::Overflow);
        assert_eq!(kind(400, "prefill + decode > context"), ErrorKind::Overflow);
        let error = ProviderError::from_stream(
            "invalid_argument",
            "Prefill tokens + Decode tokens exceed context length",
        );
        assert_eq!(error.kind, ErrorKind::Overflow);
        assert!(error.mentions_output_limit());
        let told = ProviderError::from_status(500, "x", None, Some(false));
        assert_eq!(told.kind, ErrorKind::Fatal);
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let limits = Limits {
            retry_base_ms: 100,
            retry_max_ms: 350,
            ..Limits::default()
        };
        let error = ProviderError::transient("x");
        let waits: Vec<_> = (1..=4)
            .map(|n| delay(&limits, n, &error).as_millis())
            .collect();
        assert_eq!(waits, [100, 200, 350, 350]);
    }
}
