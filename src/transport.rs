//! Streaming HTTP with server-sent events.

use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;

use crate::provider::{HttpRequest, SseEvent};
use crate::retry::ProviderError;
use crate::util;

/// Splits a byte stream into server-sent events.
#[derive(Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    event: Option<String>,
    data: Option<String>,
}

impl SseDecoder {
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<SseEvent>) {
        // Search only the new bytes, even for long lines split across many chunks.
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            let Some(end) = part.strip_suffix(b"\n") else {
                self.buffer.extend_from_slice(part);
                break;
            };
            self.buffer.extend_from_slice(end);
            let line =
                String::from_utf8_lossy(self.buffer.strip_suffix(b"\r").unwrap_or(&self.buffer));
            if line.is_empty() {
                let event = self.event.take();
                if let Some(data) = self.data.take() {
                    out.push(SseEvent { event, data });
                }
            } else {
                let (field, value) = line.split_once(':').unwrap_or((&line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "event" => self.event = Some(value.into()),
                    "data" => {
                        if let Some(data) = &mut self.data {
                            data.push('\n');
                        }
                        self.data.get_or_insert_default().push_str(value);
                    }
                    _ => {}
                }
            }
            self.buffer.clear();
        }
    }
}

pub struct EventStream {
    bytes: BoxStream<'static, reqwest::Result<Vec<u8>>>,
    decoder: SseDecoder,
    ready: std::collections::VecDeque<SseEvent>,
    idle: Duration,
}

impl EventStream {
    /// The next event, or `None` when the connection ends, using the stream's
    /// default idle timeout. Dropping the stream closes the connection.
    pub async fn next(&mut self) -> Result<Option<SseEvent>, ProviderError> {
        let deadline = tokio::time::Instant::now() + self.idle;
        self.next_before(deadline, self.idle).await
    }

    /// The next event arriving before `deadline`, or `None` when the connection
    /// ends. Non-event chunks (such as SSE `: keepalive` comments) never extend
    /// `deadline`.
    pub async fn next_before(
        &mut self,
        deadline: tokio::time::Instant,
        window: Duration,
    ) -> Result<Option<SseEvent>, ProviderError> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Ok(Some(event));
            }
            match tokio::time::timeout_at(deadline, self.bytes.next()).await {
                Err(_) => {
                    return Err(ProviderError::transient(format!(
                        "the response stalled for {}",
                        format_wait(window)
                    )));
                }
                Ok(None) => return Ok(None),
                Ok(Some(Err(error))) => {
                    return Err(ProviderError::transient(format!(
                        "the connection dropped: {}",
                        util::describe_error(&error)
                    )));
                }
                Ok(Some(Ok(chunk))) => {
                    let mut events = Vec::new();
                    self.decoder.push(&chunk, &mut events);
                    self.ready.extend(events);
                }
            }
        }
    }
}

pub(crate) fn format_wait(duration: Duration) -> String {
    let ms = duration.as_millis();
    if ms >= 1_000 && ms.is_multiple_of(1_000) {
        format!("{} s", ms / 1_000)
    } else {
        format!("{ms} ms")
    }
}

/// An HTTP client. Local endpoints never go through a proxy.
pub fn client(base_url: &str) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .tcp_keepalive(Some(Duration::from_secs(15)))
        .pool_idle_timeout(Some(Duration::from_secs(30)));
    let local = reqwest::Url::parse(base_url)
        .ok()
        .is_some_and(|url| matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")));
    if local {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|error| error.to_string())
}

pub async fn open(
    client: &reqwest::Client,
    request: &HttpRequest,
    idle: Duration,
) -> Result<EventStream, ProviderError> {
    let mut builder = client.post(&request.url).body(
        serde_json::to_vec(&request.body)
            .map_err(|error| ProviderError::fatal(error.to_string()))?,
    );
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let response = tokio::time::timeout(idle, builder.send())
        .await
        .map_err(|_| {
            ProviderError::transient(format!(
                "no response from the server after {}",
                format_wait(idle)
            ))
        })?
        .map_err(|error| ProviderError::from_send(&error, util::describe_error(&error)))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let header = |name: &str| response.headers().get(name)?.to_str().ok();
        let number = |name| header(name)?.parse::<u64>().ok();
        let retry_after = number("retry-after-ms")
            .map(Duration::from_millis)
            .or_else(|| number("retry-after").map(Duration::from_secs));
        let should_retry = header("x-should-retry").and_then(|value| value.parse::<bool>().ok());
        let body = tokio::time::timeout(idle, response.text())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        return Err(ProviderError::from_status(
            status,
            &body,
            retry_after,
            should_retry,
        ));
    }
    Ok(EventStream {
        bytes: response
            .bytes_stream()
            .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
            .boxed(),
        decoder: SseDecoder::default(),
        ready: Default::default(),
        idle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_data_is_an_event_but_a_lone_event_name_is_not() {
        let mut decoder = SseDecoder::default();
        let mut out = Vec::new();
        decoder.push(b"event: ignored\n\ndata:\n\ndata\ndata: b\r", &mut out);
        decoder.push(b"\n\r\n", &mut out);
        assert_eq!(
            out,
            [
                SseEvent {
                    event: None,
                    data: String::new()
                },
                SseEvent {
                    event: None,
                    data: "\nb".into()
                },
            ]
        );
    }

    #[test]
    fn events_split_across_chunks() {
        let mut decoder = SseDecoder::default();
        let mut out = Vec::new();
        let text =
            "event: a\r\ndata: {\"x\":\"é\"}\r\n\r\n: comment\ndata: 1\ndata: 2\n\ndata: cut";
        for byte in text.as_bytes() {
            decoder.push(std::slice::from_ref(byte), &mut out);
        }
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].event.as_deref(), Some("a"));
        assert_eq!(out[0].data, "{\"x\":\"é\"}");
        assert_eq!(out[1].data, "1\n2");
    }

    #[tokio::test]
    async fn sse_comments_never_extend_deadline() {
        let bytes = futures_util::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Some((Ok(b": keepalive\n\n".to_vec()), ()))
        })
        .boxed();
        let mut stream = EventStream {
            bytes,
            decoder: SseDecoder::default(),
            ready: Default::default(),
            idle: Duration::from_millis(120),
        };
        let started = tokio::time::Instant::now();
        let err = stream.next().await.expect_err("comments must time out");
        assert!(err.message.contains("stalled"));
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "timed out too late: {:?}",
            started.elapsed()
        );
    }
}
