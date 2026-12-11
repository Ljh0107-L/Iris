//! `web_fetch` reads a page; `web_search` asks the model service's own search.

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::config::Auth;
use crate::message::{Entry, Protocol, UserKind};
use crate::provider::{self, HttpRequest, RequestContext, Usage};
use crate::util;

use super::{CallContext, NOT_RUN, ToolOutput};

const MAX_PAGE_BYTES: usize = 5 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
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
            request.url = request
                .url
                .replace(":streamGenerateContent", ":generateContent")
                .replace("alt=sse", "");
            request.url = request.url.trim_end_matches(['?', '&']).to_string();
        }
        // The ChatGPT plan only answers in a stream.
        _ if provider.auth == Auth::Chatgpt => {}
        _ => request.body["stream"] = json!(false),
    }
    if let Some(body) = request.body.as_object_mut() {
        body.remove("tool_choice");
        body.remove("toolConfig");
        body.remove("stream_options");
    }
    Ok(request)
}

/// A streamed Responses reply, put together as the whole one would be.
fn gathered(stream: &str) -> Result<Value, String> {
    let mut output = Vec::new();
    let mut usage = None;
    for line in stream.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        match event["type"].as_str() {
            Some("response.output_item.done") => output.push(event["item"].clone()),
            Some("response.completed") => usage = Some(event["response"]["usage"].clone()),
            Some("response.failed") => {
                let error = &event["response"]["error"];
                return Err(format!(
                    "the search failed: {} {}",
                    error["code"].as_str().unwrap_or_default(),
                    error["message"].as_str().unwrap_or_default()
                ));
            }
            _ => {}
        }
    }
    let usage = usage.ok_or("the search reply was cut off")?;
    Ok(json!({"output": output, "usage": usage}))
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
                output: count(&reply["usage"]["output_tokens"]),
                ..Usage::default()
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
                output: count(&usage["candidatesTokenCount"]) + count(&usage["thoughtsTokenCount"]),
                ..Usage::default()
            }
        }
    };
    (text, sources, usage)
}

async fn run_search(query: &str, context: &CallContext) -> Result<String, String> {
    if let Some(why) = context.control.refused() {
        return Err(why);
    }
    let (provider, key) = context.toolbox.model();
    let key = key.get().await.map_err(|error| error.message)?;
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
    let reply: Value = if provider.auth == Auth::Chatgpt {
        gathered(&body)?
    } else {
        serde_json::from_str(&body)
            .map_err(|error| format!("the search reply could not be read: {error}"))?
    };
    let (mut text, sources, usage) = search_result(provider.protocol, &reply);
    context
        .toolbox
        .spent(provider.protocol, &provider.model, usage);
    if text.trim().is_empty() && sources.is_empty() {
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
    let work = tokio::time::timeout(SEARCH_TIMEOUT, run_search(query, context));
    tokio::select! {
        _ = context.stop.cancelled() => ToolOutput::error(NOT_RUN),
        result = work => match result {
            Ok(result) => result.map(|text| limit(text, context)).into(),
            Err(_) => ToolOutput::error("the search took too long"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_streamed_search_reply_reads_like_a_whole_one() {
        let item = json!({"type": "message", "content": [{"type": "output_text", "text": "Found it.",
            "annotations": [{"title": "Source", "url": "https://example.com/a"}]}]});
        let stream = format!(
            "event: response.output_item.done\ndata: {}\n\nevent: response.completed\ndata: {}\n\n",
            json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
            json!({"type": "response.completed", "response": {"usage": {"input_tokens": 9, "output_tokens": 3}}}),
        );
        let reply = gathered(&stream).unwrap();
        let (text, sources, usage) = search_result(Protocol::OpenaiResponses, &reply);
        assert_eq!(text, "Found it.");
        assert_eq!(
            sources,
            [("Source".to_string(), "https://example.com/a".to_string())]
        );
        assert_eq!((usage.input, usage.output), (9, 3));

        // A stream that stops early, or says it failed, is not a result.
        let cut = stream.split("event: response.completed").next().unwrap();
        assert!(gathered(cut).unwrap_err().contains("cut off"));
        let failed = format!(
            "data: {}\n\n",
            json!({"type": "response.failed", "response": {"error": {"code": "subscription_sharing_usage_limit_exceeded", "message": "limit"}}})
        );
        assert!(gathered(&failed).unwrap_err().contains("usage_limit"));
    }
}
