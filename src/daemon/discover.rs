//! Asking a model service what it offers, and finding where under the address
//! the user gave it serves its API.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::message::Protocol;
use crate::provider::endpoint;

const TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PAGES: usize = 20;

/// What a request to a service needs besides its path.
pub struct Access<'a> {
    pub protocol: Protocol,
    pub key: Option<&'a str>,
    pub headers: &'a BTreeMap<String, String>,
}

fn is_version(segment: &str) -> bool {
    segment
        .strip_prefix('v')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

fn last_segment(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or_default()
}

/// The base address in what the user typed: without a pasted request's query,
/// trailing slashes or the path of one of the protocol's requests.
pub fn base_of(protocol: Protocol, typed: &str) -> String {
    let mut base = typed.trim();
    if let Some(at) = base.find(['?', '#']) {
        base = &base[..at];
    }
    let mut base = base.trim_end_matches('/').to_string();
    let pasted: &[&str] = match protocol {
        Protocol::Anthropic => &["/messages"],
        Protocol::OpenaiChat | Protocol::OpenaiResponses => &["/chat/completions", "/responses"],
        Protocol::Gemini => {
            if let Some(at) = base.find("/models/") {
                base.truncate(at);
            }
            &["/models"]
        }
    };
    for path in pasted {
        if let Some(rest) = base.strip_suffix(path) {
            base = rest.to_string();
        }
    }
    base
}

/// `url` with a trailing version segment added or taken away.
fn other_form(url: &str, version: &str) -> String {
    if is_version(last_segment(url)) {
        url[..url.len() - last_segment(url).len() - 1].to_string()
    } else {
        format!("{url}/{version}")
    }
}

fn request(
    access: &Access,
    method: reqwest::Method,
    url: &str,
) -> Result<reqwest::RequestBuilder, String> {
    let client = crate::transport::client(url)?;
    let mut builder = client.request(method, url);
    if let Some(key) = access.key {
        builder = match access.protocol {
            Protocol::Anthropic => builder
                .header("x-api-key", key)
                .header("authorization", format!("Bearer {key}")),
            // Google reads a bearer token as OAuth and refuses a key there.
            Protocol::Gemini => builder.header("x-goog-api-key", key),
            _ => builder.header("authorization", format!("Bearer {key}")),
        };
    }
    if access.protocol == Protocol::Anthropic {
        builder = builder.header("anthropic-version", "2026-10-21");
    }
    for (name, value) in access.headers {
        builder = builder.header(name, value);
    }
    Ok(builder)
}

/// A refused request, in a line that never repeats the key.
fn refusal(access: &Access, status: u16, url: &str, body: &str) -> String {
    let said = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|body| body["error"]["message"].as_str().map(str::to_string));
    let mut line = format!("HTTP {status} from {url}");
    if let Some(said) = said {
        let said: String = said.chars().take(300).collect();
        let said = match access.key {
            Some(key) if !key.is_empty() => said.replace(key, "[key]"),
            _ => said,
        };
        line.push_str(&format!(": {said}"));
    }
    line
}

/// One page of a model list. An empty list is a list; a login page is not.
async fn page(access: &Access<'_>, url: &str) -> Result<(Vec<Value>, Value), (u16, String)> {
    let response = request(access, reqwest::Method::GET, url)
        .map_err(|error| (0, error))?
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            (
                0,
                format!("could not reach the service: {}", error.without_url()),
            )
        })?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err((status, refusal(access, status, url, &body)));
    }
    let parsed: Value = serde_json::from_str(&body)
        .map_err(|_| (status, format!("{url} did not answer with a model list")))?;
    let list = parsed
        .as_array()
        .or_else(|| parsed["data"].as_array())
        .or_else(|| parsed["models"].as_array())
        .cloned()
        .ok_or_else(|| (status, format!("{url} did not answer with a model list")))?;
    Ok((list, parsed))
}

/// Every page of the list at `url`.
async fn all_pages(access: &Access<'_>, url: &str) -> Result<Vec<Value>, (u16, String)> {
    let mut found = Vec::new();
    let mut next = match access.protocol {
        Protocol::Gemini => format!("{url}?pageSize=1000"),
        _ => url.to_string(),
    };
    let mut seen = Vec::new();
    for _ in 0..MAX_PAGES {
        let (list, body) = page(access, &next).await?;
        found.extend(list);
        let cursor = match access.protocol {
            Protocol::Gemini => body["nextPageToken"]
                .as_str()
                .map(|token| ("pageToken", token.to_string())),
            Protocol::Anthropic if body["has_more"] == true => body["last_id"]
                .as_str()
                .map(|id| ("after_id", id.to_string())),
            _ => None,
        };
        let Some((name, cursor)) = cursor else { break };
        if cursor.is_empty() || seen.contains(&cursor) {
            break;
        }
        let mut parsed = reqwest::Url::parse(url).map_err(|error| (0, error.to_string()))?;
        parsed.query_pairs_mut().append_pair(name, &cursor);
        if access.protocol == Protocol::Gemini {
            parsed.query_pairs_mut().append_pair("pageSize", "1000");
        }
        next = parsed.to_string();
        seen.push(cursor);
    }
    Ok(found)
}

/// What a list says about one model, under the names services use.
fn described(entry: &Value) -> Option<Value> {
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| entry[*key].as_u64().filter(|number| *number > 0))
    };
    let id = match entry {
        Value::String(id) => id.as_str(),
        _ => entry["id"].as_str().or_else(|| entry["name"].as_str())?,
    };
    let id = id.trim_start_matches("models/");
    if id.is_empty() {
        return None;
    }
    let name = entry["display_name"]
        .as_str()
        .or_else(|| entry["displayName"].as_str())
        .or_else(|| entry["id"].as_str().and(entry["name"].as_str()));
    Some(json!({
        "id": id,
        "name": name.filter(|name| *name != id),
        "context_window": first(&["context_length", "context_window", "max_context_length", "inputTokenLimit", "max_input_tokens"]),
        "max_output_tokens": first(&["max_output_tokens", "outputTokenLimit", "max_completion_tokens", "max_tokens"])
            .or_else(|| entry["top_provider"]["max_completion_tokens"].as_u64()),
    }))
}

/// Where the list of models may be, the likeliest first.
fn list_urls(protocol: Protocol, base: &str) -> Vec<String> {
    let version = if protocol == Protocol::Gemini {
        "v1beta"
    } else {
        "v1"
    };
    let mut urls = vec![
        endpoint(base, version, "models"),
        format!("{base}/models"),
        format!("{}/models", other_form(base, version)),
    ];
    let mut seen = Vec::new();
    urls.retain(|url| {
        let new = !seen.contains(url);
        seen.push(url.clone());
        new
    });
    urls
}

/// The models the service offers. A refused key says more than a missing
/// path, so the first error that is not "not found" is the one reported.
pub async fn models(access: &Access<'_>, typed: &str) -> Result<Vec<Value>, String> {
    let base = base_of(access.protocol, typed);
    let mut told: Option<(u16, String)> = None;
    for url in list_urls(access.protocol, &base) {
        match all_pages(access, &url).await {
            Ok(entries) => {
                let mut models: Vec<Value> = entries
                    .iter()
                    // Google lists models that only embed or draw among them.
                    .filter(|entry| {
                        entry["supportedGenerationMethods"]
                            .as_array()
                            .is_none_or(|methods| {
                                methods.iter().any(|method| {
                                    method.as_str().is_some_and(|m| {
                                        m.to_ascii_lowercase().ends_with("generatecontent")
                                    })
                                })
                            })
                    })
                    .filter_map(described)
                    .collect();
                models.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                return Ok(models);
            }
            Err(error) => {
                if told.as_ref().is_none_or(|(status, _)| *status == 404) {
                    told = Some(error);
                }
            }
        }
    }
    Err(told.map_or_else(|| "no answer".into(), |(_, message)| message))
}

/// The status an empty request gets, or 0 if the service cannot be reached.
/// An empty request generates nothing.
async fn probe(access: &Access<'_>, url: &str) -> u16 {
    let Ok(builder) = request(access, reqwest::Method::POST, url) else {
        return 0;
    };
    builder
        .header("content-type", "application/json")
        .body("{}")
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .map_or(0, |response| response.status().as_u16())
}

/// The address to save for what the user typed, and whether requests add their
/// paths to it as it is. Only when the usual place has no such path and the
/// other one does is the other one used: a service this computer cannot reach
/// keeps what was typed.
pub async fn resolve(access: &Access<'_>, typed: &str) -> (String, bool) {
    let base = base_of(access.protocol, typed);
    let path = match access.protocol {
        Protocol::OpenaiChat => "chat/completions",
        Protocol::OpenaiResponses => "responses",
        Protocol::Anthropic => return (base, false),
        Protocol::Gemini => {
            let usual = all_pages(access, &endpoint(&base, "v1beta", "models")).await;
            if usual.is_ok() || all_pages(access, &format!("{base}/models")).await.is_err() {
                return (base, false);
            }
            return (base, true);
        }
    };
    if probe(access, &endpoint(&base, "v1", path)).await != 404 {
        return (base, false);
    }
    // Served at the address itself, or one version segment up or down.
    for candidate in [base.clone(), other_form(&base, "v1")] {
        let status = probe(access, &format!("{candidate}/{path}")).await;
        if status != 0 && status != 404 {
            let exact = !is_version(last_segment(&candidate));
            return (candidate, exact);
        }
    }
    (base, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_request_address_becomes_its_base() {
        let cases = [
            (
                Protocol::OpenaiChat,
                " https://x.test/v1/chat/completions/ ",
                "https://x.test/v1",
            ),
            (
                Protocol::OpenaiResponses,
                "https://x.test/api/responses",
                "https://x.test/api",
            ),
            (
                Protocol::Anthropic,
                "https://x.test/v1/messages",
                "https://x.test/v1",
            ),
            (
                Protocol::Gemini,
                "https://x.test/v1beta/models/m:generateContent?key=K",
                "https://x.test/v1beta",
            ),
        ];
        for (protocol, typed, base) in cases {
            assert_eq!(base_of(protocol, typed), base, "{typed}");
        }
        assert_eq!(other_form("https://x.test/v1", "v1"), "https://x.test");
        assert_eq!(
            other_form("https://x.test/api", "v1"),
            "https://x.test/api/v1"
        );
    }
}
