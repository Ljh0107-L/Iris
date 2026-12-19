//! Streaming HTTP with server-sent events.

use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use tokio::sync::Semaphore;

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

// Large parallel child turns otherwise compete for the same uplink. Keep interactive
// sessions and small requests out of this queue.
const LARGE_UPLOAD: usize = 512 * 1024;
static CHILD_UPLOADS: Semaphore = Semaphore::const_new(2);

pub(crate) async fn prepare(
    client: &reqwest::Client,
    request: &HttpRequest,
    child: bool,
) -> Result<reqwest::RequestBuilder, ProviderError> {
    let body = serde_json::to_vec(&request.body)
        .map_err(|error| ProviderError::fatal(error.to_string()))?;
    let mut builder = client.post(&request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    if !child
        || body.len() < LARGE_UPLOAD
        || request.headers.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("transfer-encoding")
        })
    {
        return Ok(builder.body(body));
    }

    let permit = CHILD_UPLOADS
        .acquire()
        .await
        .expect("upload queue is never closed");
    // Drop the permit when HTTP has consumed the body (or the request is cancelled),
    // not when the server sends headers, which can take the whole inference time.
    let mut bytes = Bytes::from(body);
    let len = bytes.len();
    let mut permit = Some(permit);
    let chunks = futures_util::stream::iter(std::iter::from_fn(move || {
        let chunk = bytes.split_to(bytes.len().min(64 * 1024));
        if bytes.is_empty() {
            permit.take();
        }
        (!chunk.is_empty()).then_some(Ok::<_, std::io::Error>(chunk))
    }));
    Ok(builder
        .header(reqwest::header::CONTENT_LENGTH, len)
        .body(reqwest::Body::wrap_stream(chunks)))
}

pub async fn open(
    client: &reqwest::Client,
    request: &HttpRequest,
    idle: Duration,
) -> Result<EventStream, ProviderError> {
    send(prepare(client, request, false).await?, idle).await
}

pub(crate) async fn send(
    builder: reqwest::RequestBuilder,
    idle: Duration,
) -> Result<EventStream, ProviderError> {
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

    #[tokio::test]
    async fn large_child_uploads_release_slots_before_response_headers() {
        use futures_util::FutureExt;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut request = HttpRequest {
            url: format!("http://{}", listener.local_addr().unwrap()),
            headers: vec![],
            body: serde_json::json!("x".repeat(LARGE_UPLOAD)),
        };
        let client = client(&request.url).unwrap();
        let first = prepare(&client, &request, true).await.unwrap();
        let second = prepare(&client, &request, true).await.unwrap();
        assert!(prepare(&client, &request, true).now_or_never().is_none());
        // Neither a root turn nor a small child request waits behind these two.
        assert!(matches!(
            prepare(&client, &request, false).now_or_never(),
            Some(Ok(_))
        ));
        let large = request.body.take();
        assert!(matches!(
            prepare(&client, &request, true).now_or_never(),
            Some(Ok(_))
        ));
        request.body = large;

        let sending = tokio::spawn(first.send());
        tokio::time::timeout(Duration::from_secs(5), async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
            }
            let expected = serde_json::to_vec(&request.body).unwrap();
            assert!(
                headers
                    .to_lowercase()
                    .contains(&format!("content-length: {}\r\n", expected.len()))
            );
            let mut body = vec![0; expected.len()];
            reader.read_exact(&mut body).await.unwrap();
            assert!(body == expected);
            // The server hasn't replied yet, but the next upload can already start.
            let next = prepare(&client, &request, true).await.unwrap();
            assert!(!sending.is_finished());
            drop((next, second));
            assert_eq!(CHILD_UPLOADS.available_permits(), 2);
        })
        .await
        .unwrap();
        sending.abort();
    }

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
