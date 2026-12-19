//! Opt-in, synthetic wire comparisons. No Agent, tool runner, project or history.
use super::*;
use crate::provider::ResponseCache;
use tests::probe_target;

#[tokio::test]
#[ignore = "billable synthetic requests to IRIS_PROBE_MODEL; IRIS_PROBE_FAST=1 enables a speed comparison"]
async fn live_cache_comparison() -> Result<(), String> {
    let target = probe_target("low", "")?;
    let p = &target.provider;
    let responses = ResponseCache::supported(p);
    let set = tools::Toolset::for_provider(p);
    let client = transport::client(&p.base_url)?;
    let root = crate::util::new_id();
    let branch = crate::util::new_id();
    let system = prompt::prompt_for(
        std::path::Path::new("/synthetic"),
        false,
        "",
        set == tools::Toolset::Codex,
        true,
    );
    let mut cases = vec!["seed", "append", "compact", "compact-next"];
    if responses {
        cases.extend(["fork-old", "fork-shared", "effort-top", "effort-update"]);
        if std::env::var("IRIS_PROBE_FAST").as_deref() == Ok("1") {
            cases.push("speed");
        }
    }
    let user = |text: String| Entry::User {
        text,
        kind: UserKind::Input,
        batch: 0,
        images: vec![],
    };
    let mut original = vec![user(format!(
        "Synthetic reference {root}: {}\nDo not use tools. Answer only OK.",
        "one two three four five six seven eight nine ten. ".repeat(160)
    ))];
    let mut compact = vec![user(format!(
        "Synthetic handoff {root}. Task finished. No tools. Answer only OK."
    ))];
    let mut baseline = None;
    let mut comparisons = true;
    for case in cases {
        let mut provider = match case {
            "effort-top" | "effort-update" => probe_target("medium", "")?.provider,
            "speed" => probe_target("low", "fast")?.provider,
            _ => p.clone(),
        };
        if provider.base_url != p.base_url
            || provider.model != p.model
            || provider.protocol != p.protocol
        {
            return Err("configuration changed during comparison".into());
        }
        if [
            "messages",
            "input",
            "contents",
            "instructions",
            "system",
            "systemInstruction",
            "conversation",
            "previous_response_id",
            "tools",
            "tool_choice",
            "prompt_cache_key",
            "prompt_cache_options",
        ]
        .iter()
        .any(|k| provider.extra_body.contains_key(*k))
        {
            return Err("synthetic probe requires unmodified input and cache fields".into());
        }
        if responses
            && crate::thinking::request_effort(&provider)
                != Some(if case.starts_with("effort-") {
                    "medium"
                } else {
                    "low"
                })
        {
            return Err("effort comparison requires low and medium".into());
        }
        if case == "speed" && crate::thinking::request_speed(&provider) != Some("fast") {
            return Err("fast not configured".into());
        }
        let child = case.starts_with("fork-");
        if case == "fork-shared" {
            provider
                .extra_body
                .insert("prompt_cache_key".into(), serde_json::json!(root));
        }
        let role = if case == "fork-old" {
            tools::Role::Child
        } else {
            tools::Role::Root
        };
        let specs = tools::available(set, role, &provider, false);
        let mut cache = ResponseCache::new(child);
        if comparisons && case != "compact-next" {
            cache.baseline = baseline.clone();
        }
        let mut history = if case.starts_with("compact") {
            compact.clone()
        } else {
            original.clone()
        };
        if case == "effort-top"
            && let Some(Entry::Assistant(a)) = history.last_mut()
        {
            a.effort = None;
        }
        if !matches!(case, "seed" | "compact") {
            let suffix = case.split('-').next().unwrap();
            history.push(user(format!("Check {suffix}. No tools. Answer only OK.")));
        }
        loop {
            let req = provider::build_request_with_cache(
                &provider,
                target.api_key.as_deref(),
                &RequestContext {
                    system: &system,
                    tools: &specs,
                    history: &history,
                    session_id: if child { &branch } else { &root },
                    max_output_tokens: 256,
                },
                &cache,
            );
            let mut parser = provider::parser(p.protocol);
            let timeout = Duration::from_secs(45);
            let end = stream_reply(
                transport::prepare(&client, &req, child),
                StreamTimeouts {
                    first_token: timeout,
                    stream_idle: timeout,
                },
                p.protocol,
                parser.as_mut(),
                std::future::pending(),
                |_| {},
            )
            .await;
            if let SampleEnd::Failed(e) = end {
                if cache.rejected(&provider, &req.body, &e) {
                    comparisons &= cache.baseline.is_some();
                    eprintln!("{case}: compatibility retry");
                    continue;
                }
                let code = e
                    .message
                    .strip_prefix("HTTP ")
                    .and_then(|s| s.split(':').next()?.parse::<u16>().ok());
                return Err(format!(
                    "{case}: {:?} HTTP {code:?} (details withheld)",
                    e.kind
                ));
            }
            let u = parser.usage().ok_or("missing usage")?;
            eprintln!(
                "{case}: input={} read={:?} write={:?} miss={:?}",
                u.input,
                u.cache_read_reported.then_some(u.cached),
                u.cache_write,
                u.cache_miss
            );
            if case == "seed" {
                baseline = parser.response_id().map(str::to_owned);
            }
            if matches!(case, "seed" | "compact") {
                let blocks = parser.slots().collect(Keep::All);
                if blocks.iter().any(|b| b.as_tool_call().is_some()) || !has_substance(&blocks) {
                    return Err("unexpected synthetic reply; no tools executed".into());
                }
                let dest = if case == "seed" {
                    &mut original
                } else {
                    &mut compact
                };
                dest.push(Entry::Assistant(Assistant {
                    protocol: p.protocol,
                    model: p.model.clone(),
                    effort: cache.effort(p).map(str::to_owned),
                    blocks,
                    stop: parser.stop(),
                    interrupted: false,
                    metrics: None,
                }));
            }
            break;
        }
    }
    Ok(())
}
