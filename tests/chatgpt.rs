//! Signing in with ChatGPT, against a fake of OpenAI's sign-in service and a
//! test that plays the browser.
//!
//! Passing here says nothing certain about the real service.

mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use iris::message::Protocol;
use iris::util;
use serde_json::{Value, json};
use support::daemon::{Client, World};
use support::script::{reply, status, text};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CLIENT: &str = "oaiapp_test";
const GRANTED: &str =
    "chatgpt.tokens.use.direct email offline_access openid profile resource.invoke";

fn base64url(bytes: &[u8]) -> String {
    util::base64(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

/// The content of the DER item at the start of `data`, and what follows it.
fn der_item(data: &[u8]) -> (&[u8], &[u8]) {
    let (length, head) = if data[1] & 0x80 == 0 {
        (data[1] as usize, 2)
    } else {
        let count = (data[1] & 0x7f) as usize;
        let length = data[2..2 + count]
            .iter()
            .fold(0usize, |sum, byte| (sum << 8) | *byte as usize);
        (length, 2 + count)
    };
    (&data[head..head + length], &data[head + length..])
}

#[derive(Default)]
struct Seen {
    /// What the sign-in under way must match.
    challenge: String,
    nonce: String,
    /// The request under way registers Iris. As at OpenAI, the code that
    /// comes with a registration is not taken.
    registering: bool,
    /// Forms sent to the token address.
    forms: Vec<HashMap<String, String>>,
    revoked: Vec<String>,
    renewals: usize,
    /// Refuses every renewal as a sign-in that is over.
    ended: bool,
}

/// A stand-in for auth.openai.com.
struct Issuer {
    url: String,
    key: KeyPair,
    seen: Mutex<Seen>,
}

impl Issuer {
    async fn start() -> Arc<Issuer> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = Arc::new(Issuer {
            url: format!("http://{}", listener.local_addr().unwrap()),
            key: KeyPair::generate(KeySize::Rsa2048).unwrap(),
            seen: Mutex::default(),
        });
        let serving = issuer.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(serving.clone().serve(socket));
            }
        });
        issuer
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap()
    }

    fn jwks(&self) -> Value {
        let public = self.key.public_key();
        let (sequence, _) = der_item(public.as_ref());
        let (n, rest) = der_item(sequence);
        let (e, _) = der_item(rest);
        let n = n.strip_prefix(&[0]).unwrap_or(n);
        json!({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256", "kid": "test",
                         "n": base64url(n), "e": base64url(e)}]})
    }

    fn id_token(&self, nonce: &str) -> String {
        let header = json!({"alg": "RS256", "kid": "test"});
        let claims = json!({"iss": self.url, "aud": CLIENT, "sub": "user-1",
            "email": "me@example.com", "nonce": nonce, "exp": util::unix_seconds() + 600});
        let signed = format!(
            "{}.{}",
            base64url(header.to_string().as_bytes()),
            base64url(claims.to_string().as_bytes())
        );
        let mut signature = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signed.as_bytes(),
                &mut signature,
            )
            .unwrap();
        format!("{signed}.{}", base64url(&signature))
    }

    fn token(&self, form: &HashMap<String, String>) -> (u16, Value) {
        let mut seen = self.seen();
        seen.forms.push(form.clone());
        let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
        let refused = |code: &str| (400, json!({"error": code, "error_description": "refused"}));
        if field("client_id") != CLIENT || field("resource") != "https://api.openai.com/v1" {
            return refused("invalid_client");
        }
        match field("grant_type") {
            "authorization_code" => {
                let proved = base64url(digest(&SHA256, field("code_verifier").as_bytes()).as_ref());
                if seen.registering || field("code") != "the-code" || proved != seen.challenge {
                    return (400, json!({"error": "invalid_grant"}));
                }
                // About to end, so that the first use renews it.
                (
                    200,
                    json!({"access_token": "plan-token-1", "refresh_token": "refresh-1",
                    "id_token": self.id_token(&seen.nonce), "token_type": "Bearer",
                    "expires_in": 60, "scope": GRANTED}),
                )
            }
            "refresh_token" => {
                let current = format!("refresh-{}", seen.renewals + 1);
                if seen.ended || field("refresh_token") != current {
                    return refused("refresh_token_invalidated");
                }
                seen.renewals += 1;
                let number = seen.renewals + 1;
                (
                    200,
                    json!({"access_token": format!("plan-token-{number}"),
                    "refresh_token": format!("refresh-{number}"), "expires_in": 3600}),
                )
            }
            _ => refused("unsupported_grant_type"),
        }
    }

    async fn serve(self: Arc<Self>, mut socket: TcpStream) {
        let mut data = Vec::new();
        let mut buffer = [0u8; 16 * 1024];
        let (head, mut body) = loop {
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break (
                    String::from_utf8_lossy(&data[..end]).into_owned(),
                    data[end + 4..].to_vec(),
                );
            }
            match socket.read(&mut buffer).await {
                Ok(length) if length > 0 => data.extend_from_slice(&buffer[..length]),
                _ => return,
            }
        };
        let wanted: usize = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok())
            .unwrap_or(0);
        while body.len() < wanted {
            match socket.read(&mut buffer).await {
                Ok(length) if length > 0 => body.extend_from_slice(&buffer[..length]),
                _ => return,
            }
        }
        let path = head.split(' ').nth(1).unwrap_or_default().to_string();
        let form: HashMap<String, String> =
            reqwest::Url::parse(&format!("http://x/?{}", String::from_utf8_lossy(&body)))
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect();
        let (code, answer) = match path.as_str() {
            "/.well-known/jwks.json" => (200, self.jwks().to_string()),
            "/api/accounts/oauth/token" => {
                let (code, answer) = self.token(&form);
                (code, answer.to_string())
            }
            "/api/accounts/oauth/revoke" => {
                self.seen().revoked.push(form["token"].clone());
                (200, String::new())
            }
            _ => (404, String::new()),
        };
        let response = format!(
            "HTTP/1.1 {code} Fake\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
            answer.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
    }
}

/// A daemon that signs in at `issuer` and sends plan requests to the fake
/// model service.
async fn world(issuer: &Issuer) -> World {
    let mut world = World::new(Protocol::OpenaiResponses).await;
    world.stop().await;
    world.env.push(("IRIS_CHATGPT_ISSUER", issuer.url.clone()));
    world
        .env
        .push(("IRIS_CHATGPT_API", format!("{}/v1", world.server.url)));
    world.start().await;
    world
}

fn asked(url: &str, name: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Tells the stand-in what the request for `url` must be answered with.
fn note(issuer: &Issuer, url: &str) {
    assert!(
        url.starts_with(&format!("{}/api/accounts/authorize?", issuer.url)),
        "{url}"
    );
    let mut seen = issuer.seen();
    seen.challenge = asked(url, "code_challenge").unwrap();
    seen.nonce = asked(url, "nonce").unwrap();
    seen.registering = asked(url, "client_id").as_deref() == Some("dynamic_agent_client");
}

/// Starts a sign-in and returns the page the browser would open.
async fn start(client: &mut Client, issuer: &Issuer) -> String {
    let url = client.call("chatgpt.signIn", json!({})).await["url"]
        .as_str()
        .unwrap()
        .to_string();
    note(issuer, &url);
    url
}

/// What the browser does once the user has answered: it goes back to Iris.
/// The answer is the status, and the page or the address it is sent on to.
async fn come_back(url: &str, answer: &[(&str, &str)]) -> (u16, String) {
    let mut back = reqwest::Url::parse(&asked(url, "redirect_uri").unwrap()).unwrap();
    assert_eq!(back.host_str(), Some("127.0.0.1"));
    assert_eq!(back.path(), "/auth/callback");
    back.query_pairs_mut()
        .append_pair("state", &asked(url, "state").unwrap())
        .extend_pairs(answer);
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(back)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    match response.headers().get("location") {
        Some(onward) => (status, onward.to_str().unwrap().to_string()),
        None => (status, response.text().await.unwrap()),
    }
}

/// A first sign-in as it goes at OpenAI: Iris is registered, the code that
/// comes with the registration is refused, and Iris sends the browser back to
/// ask as the client it was issued. Returns both pages and the last answer.
async fn register(client: &mut Client, issuer: &Issuer) -> (String, String, (u16, String)) {
    let first = start(client, issuer).await;
    assert_eq!(
        asked(&first, "client_id").as_deref(),
        Some("dynamic_agent_client")
    );
    assert_eq!(asked(&first, "agent_name_hint").as_deref(), Some("Iris"));
    let (status, second) = come_back(
        &first,
        &[
            ("code", "registration-code"),
            ("scope", GRANTED),
            ("client_id", CLIENT),
        ],
    )
    .await;
    assert_eq!(status, 302, "{second}");
    assert_eq!(asked(&second, "client_id").as_deref(), Some(CLIENT));
    assert_eq!(asked(&second, "agent_name_hint"), None);
    assert_eq!(
        asked(&second, "redirect_uri"),
        asked(&first, "redirect_uri")
    );
    assert_eq!(
        asked(&second, "ext_agent_host_id"),
        asked(&first, "ext_agent_host_id")
    );
    assert_ne!(asked(&second, "state"), asked(&first, "state"));
    (first, second.clone(), (0, second))
}

/// The whole of a first sign-in, to the page that says it worked.
async fn sign_in(client: &mut Client, issuer: &Issuer) -> (String, String) {
    let (first, second, _) = register(client, issuer).await;
    note(issuer, &second);
    // Asked as the issued client, OpenAI need not name it again.
    let (status, page) = come_back(&second, &[("code", "the-code"), ("scope", GRANTED)]).await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("signed in"), "{page}");
    (first, second)
}

async fn plan(client: &mut Client) -> Value {
    client.call("settings.get", json!({})).await["chatgpt"].clone()
}

/// Waits until no sign-in is under way and returns how it stands.
async fn settled(client: &mut Client) -> Value {
    client
        .wait(|e| e["event"] == "settings" && e["data"]["chatgpt"]["signing_in"] == false)
        .await["data"]
        .clone()
}

fn saved(world: &World) -> Value {
    serde_json::from_str(&std::fs::read_to_string(world.path("data/chatgpt.json")).unwrap())
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_in_adds_the_plan_and_its_requests_carry_the_renewed_sign_in() {
    let issuer = Issuer::start().await;
    let world = world(&issuer).await;
    let mut client = world.client().await;
    assert_eq!(plan(&mut client).await["signed_in"], false);

    // The first sign-in asks OpenAI for a client of its own, keeps the one it
    // is issued although the code is refused, and asks again as that client.
    let (first, second, _) = register(&mut client, &issuer).await;
    assert_eq!(plan(&mut client).await["signing_in"], true);
    assert_eq!(saved(&world)["client_id"], CLIENT);
    assert_eq!(saved(&world)["tokens"], Value::Null);
    note(&issuer, &second);
    let (code, page) = come_back(&second, &[("code", "the-code"), ("scope", GRANTED)]).await;
    assert_eq!(code, 200, "{page}");
    assert!(page.contains("signed in"), "{page}");

    let settings = settled(&mut client).await;
    let plan_state = &settings["chatgpt"];
    assert_eq!(plan_state["signed_in"], true);
    assert_eq!(plan_state["email"], "me@example.com");
    assert_eq!(plan_state["service"], "ChatGPT");
    assert_eq!(plan_state["error"], Value::Null);
    let service = settings["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "ChatGPT")
        .unwrap();
    assert_eq!(service["auth"], "chatgpt");
    assert_eq!(service["has_key"], true);
    let models: Vec<(&str, bool)> = service["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["id"].as_str().unwrap(),
                m["local_only"].as_bool().unwrap(),
            )
        })
        .collect();
    // Every model of the plan stays on this computer.
    assert_eq!(models, [("fake-large", true), ("fake-model", true)]);

    // Both exchanges named the issued client and proved their own attempt, and
    // the token that was about to end was renewed before the models were asked for.
    {
        let seen = issuer.seen();
        let grants: Vec<&str> = seen
            .forms
            .iter()
            .map(|f| f["grant_type"].as_str())
            .collect();
        assert_eq!(
            grants,
            ["authorization_code", "authorization_code", "refresh_token"]
        );
        assert_eq!(seen.forms[0]["code"], "registration-code");
        assert_eq!(seen.forms[0]["client_id"], CLIENT);
        assert_eq!(seen.forms[1]["code"], "the-code");
        assert_eq!(
            seen.forms[1]["redirect_uri"],
            asked(&first, "redirect_uri").unwrap()
        );
        assert_ne!(
            seen.forms[0]["code_verifier"],
            seen.forms[1]["code_verifier"]
        );
        assert_eq!(seen.renewals, 1);
    }
    let listed = world.server.model_list_headers();
    assert_eq!(
        listed.last().unwrap()["authorization"],
        "Bearer plan-token-2"
    );

    // The sign-in is in a file for the user alone, never in config.toml.
    use std::os::unix::fs::PermissionsExt;
    let file = world.path("data/chatgpt.json");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let config = std::fs::read_to_string(world.path("data/config.toml")).unwrap();
    assert!(config.contains("auth = \"chatgpt\""), "{config}");
    assert!(
        !config.contains("plan-token") && !config.contains("refresh-"),
        "{config}"
    );

    // A conversation with it: signed with the sign-in, and without a limit of
    // its own on the output, which the plan does not accept.
    let id = client
        .call(
            "sessions.create",
            json!({"cwd": world.project(), "provider": "ChatGPT", "model": "fake-model"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    client.call("session.open", json!({"id": id})).await;
    world.server.push(reply(vec![text("Paid by the plan.")]));
    client
        .call("session.send", json!({"id": id, "text": "hello"}))
        .await;
    client.idle().await;
    let request = world.server.requests().pop().unwrap();
    assert_eq!(request.headers["authorization"], "Bearer plan-token-2");
    assert_eq!(request.body["store"], false);
    assert_eq!(request.body["stream"], true);
    assert!(
        request.body.get("max_output_tokens").is_none(),
        "{}",
        request.body
    );
    assert_eq!(issuer.seen().renewals, 1);

    // The plan's limit is said once, not asked for again and again.
    let limit =
        r#"{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit"}}"#;
    world.server.push(status(429, &[], limit));
    let before = world.server.requests().len();
    client
        .call("session.send", json!({"id": id, "text": "more"}))
        .await;
    let error = client.wait_data("error").await;
    assert!(
        error["text"]
            .as_str()
            .unwrap()
            .contains("subscription_sharing_usage_limit_exceeded"),
        "{error}"
    );
    client.idle().await;
    assert_eq!(world.server.requests().len(), before + 1);

    // Signing out tells OpenAI, and the plan's models are gone.
    let out = client.call("chatgpt.signOut", json!({})).await;
    assert_eq!(out["revoked"], true);
    assert_eq!(issuer.seen().revoked, ["refresh-2"]);
    let settings = client.call("settings.get", json!({})).await;
    assert_eq!(settings["chatgpt"]["signed_in"], false);
    assert_eq!(settings["chatgpt"]["service"], Value::Null);
    assert!(
        !settings["providers"].to_string().contains("ChatGPT"),
        "{settings}"
    );
    assert_eq!(saved(&world)["tokens"], Value::Null);

    // Signing in again names the client OpenAI issued, and can be given up.
    let again = start(&mut client, &issuer).await;
    assert_eq!(asked(&again, "client_id").as_deref(), Some(CLIENT));
    assert_eq!(
        asked(&again, "login_hint").as_deref(),
        Some("me@example.com")
    );
    assert_eq!(asked(&again, "agent_name_hint"), None);
    assert_eq!(
        asked(&again, "ext_agent_host_id"),
        asked(&first, "ext_agent_host_id")
    );
    client.call("chatgpt.cancel", json!({})).await;
    assert_eq!(plan(&mut client).await["signing_in"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_or_forged_answer_signs_nobody_in() {
    let issuer = Issuer::start().await;
    let world = world(&issuer).await;
    let mut client = world.client().await;

    // The user says no in the browser.
    let url = start(&mut client, &issuer).await;
    let (code, page) = come_back(&url, &[("error", "access_denied")]).await;
    assert_eq!(code, 400);
    assert!(page.contains("did not allow"), "{page}");
    let settings = settled(&mut client).await;
    assert_eq!(settings["chatgpt"]["signed_in"], false);
    assert!(
        settings["chatgpt"]["error"]
            .as_str()
            .unwrap()
            .contains("did not allow"),
        "{settings}"
    );

    // Something else that finds the port is turned away, and the wait goes on.
    let url = start(&mut client, &issuer).await;
    assert_eq!(plan(&mut client).await["error"], Value::Null);
    let mut forged = reqwest::Url::parse(&asked(&url, "redirect_uri").unwrap()).unwrap();
    forged.query_pairs_mut().extend_pairs([
        ("code", "the-code"),
        ("state", "someone-elses"),
        ("client_id", CLIENT),
    ]);
    let turned_away = iris::transport::client(forged.as_str())
        .unwrap()
        .get(forged)
        .send()
        .await
        .unwrap();
    assert_eq!(turned_away.status().as_u16(), 400);
    assert_eq!(plan(&mut client).await["signing_in"], true);
    assert_eq!(saved(&world)["client_id"], Value::Null);
    client.call("chatgpt.cancel", json!({})).await;

    // A sign-in whose ID token was made for another attempt.
    let (_, second, _) = register(&mut client, &issuer).await;
    note(&issuer, &second);
    issuer.seen().nonce = "another".into();
    let (code, page) = come_back(&second, &[("code", "the-code"), ("scope", GRANTED)]).await;
    assert_eq!(code, 400, "{page}");
    let settings = settled(&mut client).await;
    assert_eq!(settings["chatgpt"]["signed_in"], false);
    assert!(
        !settings["providers"].to_string().contains("ChatGPT"),
        "{settings}"
    );
    assert!(world.server.model_list_headers().is_empty());

    // A code that is refused again after the second request ends the attempt,
    // and the client OpenAI issued is kept for the next one.
    let url = start(&mut client, &issuer).await;
    assert_eq!(asked(&url, "client_id").as_deref(), Some(CLIENT));
    let (code, page) = come_back(&url, &[("code", "a-stale-code")]).await;
    assert_eq!(code, 400, "{page}");
    assert!(page.contains("invalid_grant"), "{page}");
    assert_eq!(settled(&mut client).await["chatgpt"]["signed_in"], false);
    assert_eq!(saved(&world)["client_id"], CLIENT);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_that_is_over_says_so_and_asks_nothing() {
    let issuer = Issuer::start().await;
    let world = world(&issuer).await;
    let mut client = world.client().await;
    sign_in(&mut client, &issuer).await;
    assert_eq!(settled(&mut client).await["chatgpt"]["signed_in"], true);

    // The token ends and OpenAI no longer renews it.
    let file = world.path("data/chatgpt.json");
    let mut record = saved(&world);
    record["tokens"]["expires_at"] = json!(1);
    std::fs::write(&file, record.to_string()).unwrap();
    issuer.seen().ended = true;

    let id = client
        .call(
            "sessions.create",
            json!({"cwd": world.project(), "provider": "ChatGPT", "model": "fake-model"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    client.call("session.open", json!({"id": id})).await;
    client
        .call("session.send", json!({"id": id, "text": "hello"}))
        .await;
    let error = client.wait_data("error").await;
    assert!(
        error["text"].as_str().unwrap().contains("Sign in again"),
        "{error}"
    );
    client.idle().await;
    assert!(world.server.requests().is_empty());
    // The service stays, shown as signed out, until the user signs in again.
    let settings = client.call("settings.get", json!({})).await;
    assert_eq!(settings["chatgpt"]["signed_in"], false);
    assert_eq!(settings["chatgpt"]["service"], "ChatGPT");
}
