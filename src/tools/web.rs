//! `web_fetch` reads a page; `web_search` asks the model service's own search.

use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::message::{Entry, Protocol, UserKind};
use crate::provider::{self, HttpRequest, RequestContext, Usage};
use crate::util;

use super::{CallContext, NOT_RUN, ToolOutput};

const MAX_PAGE_BYTES: usize = 5 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_SEARCH_FAILURES: usize = 2;
const SEARCH_PAUSED: &str = "Web search failed twice in a row. No more searches this turn. Use web_fetch with a known URL or explain what could not be verified.";
const GEMINI_SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const SEARCH_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_REDIRECTS: usize = 10;

fn client(url: &reqwest::Url) -> Result<reqwest::Client, String> {
    let host = url.host_str().unwrap_or_default().to_string();
    // Permission was given for one host, so a redirect elsewhere is reported
    // instead of followed.
    let redirects = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if attempt.url().host_str() == Some(host.as_str()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    let mut builder = reqwest::Client::builder()
        .redirect(redirects)
        .connect_timeout(Duration::from_secs(20))
        .user_agent("Iris/0.1");
    if matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|error| error.to_string())
}

fn readable(content_type: &str, body: &[u8]) -> Result<String, String> {
    let kind = content_type.to_ascii_lowercase();
    let textual = kind.is_empty()
        || kind.starts_with("text/")
        || ["json", "xml", "javascript", "yaml", "toml", "markdown"]
            .iter()
            .any(|part| kind.contains(part));
    if !textual || body.contains(&0) {
        return Err(format!("the page is not text ({content_type})"));
    }
    let text = String::from_utf8_lossy(body);
    let start = text.trim_start().get(..15).unwrap_or_default();
    if kind.contains("html") || start.eq_ignore_ascii_case("<!doctype html>") {
        return htmd::HtmlToMarkdown::builder()
            .skip_tags(vec!["script", "style", "svg", "noscript", "iframe", "head"])
            .build()
            .convert(&text)
            .map_err(|error| format!("could not read the page: {error}"));
    }
    Ok(text.into_owned())
}

async fn download(address: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(address).map_err(|error| format!("{address}: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https addresses can be fetched".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("addresses with a user name or password are not fetched".into());
    }
    let response = client(&url)?
        .get(url.clone())
        .send()
        .await
        .map_err(|error| format!("could not fetch {address}: {error}"))?;
    let status = response.status();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    if status.is_redirection() {
        let target = url
            .join(&header("location"))
            .map_or_else(|_| header("location"), |target| target.to_string());
        return Err(format!(
            "{address} redirects to another site: {target}\nCall web_fetch with that address if you want it."
        ));
    }
    let content_type = header("content-type");
    let mut body = Vec::new();
    let mut cut = false;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
        if body.len() > MAX_PAGE_BYTES {
            body.truncate(MAX_PAGE_BYTES);
            cut = true;
            break;
        }
    }
    let mut text = readable(&content_type, &body)?;
    if cut {
        text.push_str("\n[the page was cut off: size limit]");
    }
    if !status.is_success() {
        return Err(format!("{address} answered {status}\n\n{text}"));
    }
    Ok(text)
}

/// Long text is cut in the middle; the whole of it is kept in a file.
fn limit(text: String, context: &CallContext) -> String {
    match util::truncate_middle(&text, context.toolbox.max_output_chars) {
        Some(cut) => {
            let path = context
                .toolbox
                .outputs
                .join(format!("page-{}.md", util::new_id()));
            match std::fs::write(&path, &text) {
                Ok(()) => format!("{cut}\n\n[full text: {}]", path.display()),
                Err(_) => cut,
            }
        }
        None => text,
    }
}

pub async fn fetch(arguments: &Value, context: &CallContext) -> ToolOutput {
    let Some(address) = arguments["url"].as_str() else {
        return ToolOutput::error("missing required string argument `url`");
    };
    let work = tokio::time::timeout(FETCH_TIMEOUT, download(address));
    tokio::select! {
        _ = context.stop.cancelled() => ToolOutput::error(NOT_RUN),
        result = work => match result {
            Ok(Ok(text)) => ToolOutput::ok(limit(text, context)),
            Ok(Err(error)) => ToolOutput::error(limit(error, context)),
            Err(_) => ToolOutput::error(format!("{address} took too long")),
        },
    }
}

/// A one-off request that gives the model only the service's own search.
fn search_request(
    provider: &crate::config::Provider,
    key: Option<&str>,
    query: &str,
) -> Result<HttpRequest, String> {
    let history = [Entry::User {
        text: format!(
            "Search the web for: {query}\nReport what you found, with the address of each source."
        ),
        kind: UserKind::Input,
        batch: 0,
        images: Vec::new(),
        sender: None,
    }];
    let tool = match provider.protocol {
        Protocol::Anthropic => {
            json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 5})
        }
        Protocol::OpenaiResponses => json!({"type": "web_search"}),
        Protocol::Gemini => json!({"google_search": {}}),
        Protocol::OpenaiChat => {
            return Err("this model service speaks Chat Completions, which has no web search. Use web_fetch with a known address, or switch to a service that has search.".into());
        }
    };
    let mut request = provider::build_request(
        provider,
        key,
        &RequestContext {
            system: "You search the web and report the results.",
            tools: &[],
            history: &history,
            session_id: "web-search",
            max_output_tokens: provider.max_output_tokens.min(8_000),
        },
    );
    request.body["tools"] = json!([tool]);
    match provider.protocol {
        Protocol::Gemini => {
            // Search is a separate retrieval call. Do not spend its entire
            // output budget on the conversation's high-effort reasoning.
            let listed = provider.listed(&provider.model);
            let thinking = &mut request.body["generationConfig"]["thinkingConfig"];
            if (thinking.is_object() || thinking.is_null())
                && thinking.get("thinkingBudget").is_none()
                && crate::thinking::offered(listed).contains(&"low")
            {
                let low = listed
                    .and_then(|m| m.thinking.get("low"))
                    .map_or("low", String::as_str);
                thinking["thinkingLevel"] = json!(low);
                thinking["includeThoughts"] = json!(false);
            }
            request.url = request
                .url
                .replace(":streamGenerateContent", ":generateContent")
                .replace("alt=sse", "");
            request.url = request.url.trim_end_matches(['?', '&']).to_string();
        }
        _ => request.body["stream"] = json!(false),
    }
    if let Some(body) = request.body.as_object_mut() {
        body.remove("tool_choice");
        body.remove("toolConfig");
        body.remove("stream_options");
    }
    Ok(request)
}

/// The text, sources and token use of a search reply.
fn search_result(protocol: Protocol, reply: &Value) -> (String, Vec<(String, String)>, Usage) {
    let mut text = String::new();
    let mut sources: Vec<(String, String)> = Vec::new();
    let mut add = |title: &Value, url: &Value| {
        if let Some(url) = url.as_str()
            && !sources.iter().any(|(_, known)| known == url)
        {
            sources.push((title.as_str().unwrap_or(url).to_string(), url.to_string()));
        }
    };
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let count = |value: &Value| value.as_u64().unwrap_or_default();
    let usage = match protocol {
        Protocol::Anthropic => {
            for block in list(&reply["content"]) {
                if let Some(part) = block["text"].as_str() {
                    text.push_str(part);
                }
                for citation in list(&block["citations"]) {
                    add(&citation["title"], &citation["url"]);
                }
                if block["type"] == "web_search_tool_result" {
                    for result in list(&block["content"]) {
                        add(&result["title"], &result["url"]);
                    }
                }
            }
            let usage = &reply["usage"];
            Usage {
                input: count(&usage["input_tokens"])
                    + count(&usage["cache_read_input_tokens"])
                    + count(&usage["cache_creation_input_tokens"]),
                cached: count(&usage["cache_read_input_tokens"]),
                output: count(&usage["output_tokens"]),
                ..Usage::default()
            }
        }
        Protocol::OpenaiResponses | Protocol::OpenaiChat => {
            for item in list(&reply["output"]) {
                for part in list(&item["content"]) {
                    if let Some(piece) = part["text"].as_str() {
                        text.push_str(piece);
                    }
                    for note in list(&part["annotations"]) {
                        add(&note["title"], &note["url"]);
                    }
                }
            }
            Usage {
                input: count(&reply["usage"]["input_tokens"]),
                cached: count(&reply["usage"]["input_tokens_details"]["cached_tokens"]),
                output: count(&reply["usage"]["output_tokens"]),
                reasoning: count(&reply["usage"]["output_tokens_details"]["reasoning_tokens"]),
            }
        }
        Protocol::Gemini => {
            let candidate = &reply["candidates"][0];
            for part in list(&candidate["content"]["parts"]) {
                if part["thought"] != true
                    && let Some(piece) = part["text"].as_str()
                {
                    text.push_str(piece);
                }
            }
            for chunk in list(&candidate["groundingMetadata"]["groundingChunks"]) {
                add(&chunk["web"]["title"], &chunk["web"]["uri"]);
            }
            let usage = &reply["usageMetadata"];
            Usage {
                input: count(&usage["promptTokenCount"]),
                cached: count(&usage["cachedContentTokenCount"]),
                output: count(&usage["candidatesTokenCount"]) + count(&usage["thoughtsTokenCount"]),
                reasoning: count(&usage["thoughtsTokenCount"]),
            }
        }
    };
    (text, sources, usage)
}

async fn run_search(
    query: &str,
    context: &CallContext,
    provider: crate::config::Provider,
    key: Option<String>,
) -> Result<String, String> {
    if let Some(why) = context.control.refused() {
        return Err(why);
    }
    let request = search_request(&provider, key.as_deref(), query)?;
    let client = crate::transport::client(&provider.base_url)?;
    let mut builder = client
        .post(&request.url)
        .body(serde_json::to_vec(&request.body).map_err(|error| error.to_string())?);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let response = builder
        .send()
        .await
        .map_err(|error| format!("the search failed: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("the search failed: {error}"))?;
    if !status.is_success() {
        let body: String = body.chars().take(600).collect();
        return Err(format!(
            "the model service refused the search ({status}). It may not offer web search.\n{body}"
        ));
    }
    let reply: Value = serde_json::from_str(&body)
        .map_err(|error| format!("the search reply could not be read: {error}"))?;
    let (mut text, sources, usage) = search_result(provider.protocol, &reply);
    context
        .toolbox
        .spent(provider.protocol, &provider.model, usage);
    if text.trim().is_empty() && sources.is_empty() {
        if provider.protocol == Protocol::Gemini {
            let reason = reply["candidates"][0]["finishReason"]
                .as_str()
                .or_else(|| reply["promptFeedback"]["blockReason"].as_str())
                .unwrap_or("unknown");
            return Err(format!(
                "Gemini returned no usable search text or sources (finish: {reason}, reasoning tokens: {}). Do not repeat this search. Try web_fetch with a known URL.",
                usage.reasoning
            ));
        }
        return Err("the search returned nothing".into());
    }
    if !sources.is_empty() {
        text.push_str("\n\nSources:\n");
        for (title, url) in sources {
            text.push_str(&format!("- {title}: {url}\n"));
        }
    }
    Ok(text)
}

pub async fn search(arguments: &Value, context: &CallContext) -> ToolOutput {
    let Some(query) = arguments["query"].as_str().filter(|q| !q.trim().is_empty()) else {
        return ToolOutput::error("missing required string argument `query`");
    };
    if context.toolbox.search_failures.load(Ordering::Relaxed) >= MAX_SEARCH_FAILURES {
        return ToolOutput::error(SEARCH_PAUSED);
    }
    let (provider, key) = context.toolbox.model();
    let deadline = if provider.protocol == Protocol::Gemini {
        GEMINI_SEARCH_TIMEOUT
    } else {
        SEARCH_TIMEOUT
    };
    let work = tokio::time::timeout(deadline, run_search(query, context, provider, key));
    let result = tokio::select! {
        biased;
        _ = context.stop.cancelled() => return ToolOutput::error(NOT_RUN),
        result = work => result.unwrap_or_else(|_| Err(format!(
            "Web search timed out after {}s. Try web_fetch with a known URL.", deadline.as_secs()
        ))),
    };
    match result {
        Ok(text) => {
            context.toolbox.reset_search_failures();
            ToolOutput::ok(limit(text, context))
        }
        Err(error) => {
            let failures = context
                .toolbox
                .search_failures
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            let mut message = limit(error, context);
            if failures >= MAX_SEARCH_FAILURES {
                message.push('\n');
                message.push_str(SEARCH_PAUSED);
            }
            ToolOutput::error(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gemini_search_is_independent_of_main_turn_effort() {
        let mut provider = crate::config::Config::parse(
            r#"
[providers.p]
protocol="gemini"
base_url="https://example.test/v1"
[[providers.p.models]]
id="neon"
thinking={low="LOW"}
"#,
        )
        .unwrap()
        .providers
        .remove("p")
        .unwrap();
        let initial = search_request(&provider, None, "example").unwrap();
        assert_eq!(
            initial.body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );
        crate::thinking::apply(&mut provider, "xhigh");
        let req = search_request(&provider, None, "example").unwrap();
        assert_eq!(
            req.body["generationConfig"]["thinkingConfig"],
            json!({"thinkingLevel":"LOW","includeThoughts":false})
        );
        assert_eq!(
            provider.extra_body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "xhigh"
        );
        assert_eq!(
            req.url,
            "https://example.test/v1/models/neon:generateContent"
        );
        assert_eq!(req.body["tools"], json!([{"google_search":{}}]));
        provider.models[0]
            .thinking
            .insert("low".into(), String::new());
        let req = search_request(&provider, None, "example").unwrap();
        assert_ne!(
            req.body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "low"
        );
    }
    #[test]
    fn search_keeps_sources_and_counts_cache_and_thoughts() {
        let (text, sources, usage) = search_result(
            Protocol::Gemini,
            &json!({
                "candidates":[{"content":{"parts":[{"thought":true,"text":"private"}]},"groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://example.org"}}]}}],
                "usageMetadata":{"promptTokenCount":23,"cachedContentTokenCount":12,"thoughtsTokenCount":17}
            }),
        );
        assert!(text.is_empty());
        assert_eq!(sources.len(), 1);
        assert_eq!((usage.input, usage.cached, usage.reasoning), (23, 12, 17));
        let (_, _, usage) = search_result(
            Protocol::OpenaiResponses,
            &json!({"usage":{"input_tokens":3300,"input_tokens_details":{"cached_tokens":2560}}}),
        );
        assert_eq!(usage.cached, 2560);
    }
}
