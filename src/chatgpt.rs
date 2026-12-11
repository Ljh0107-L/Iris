//! Signing in with ChatGPT, so that requests are paid for by the user's
//! ChatGPT plan: <https://developers.openai.com/siwc/token-sharing-open-source>.
//!
//! The sign-in stays on this computer: it is kept in a file only the user can
//! read, and hosts reached over SSH never get it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::home::Home;
use crate::retry::ProviderError;
use crate::util;

/// Where the user sets how much of the plan Iris may use.
pub const USAGE_PAGE: &str = "https://chatgpt.com/settings/usage";
/// Where requests paid for by the plan go.
pub const API: &str = "https://api.openai.com/v1";
/// Another address for them, for tests.
const API_ENV: &str = "IRIS_CHATGPT_API";
const ISSUER: &str = "https://auth.openai.com";
/// Another sign-in service, for tests.
const ISSUER_ENV: &str = "IRIS_CHATGPT_ISSUER";
/// How the app is named to the user when they approve it.
const APP_NAME: &str = "Iris";
/// The client to ask as until OpenAI has issued this app its own.
const NEW_CLIENT: &str = "dynamic_agent_client";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Without this one the sign-in does not pay for requests.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
/// The browser comes back here. Only the port may differ between sign-ins.
pub const CALLBACK_PATH: &str = "/auth/callback";
pub const CALLBACK_PORT: u16 = 1455;
const TIMEOUT: Duration = Duration::from_secs(30);
/// A token this close to its end, in seconds, is renewed before it is used.
const RENEW_BEFORE: u64 = 300;
const SIGNED_OUT: &str = "You are signed out of ChatGPT. Sign in again in Settings → Models.";

/// The address requests go to.
pub fn api() -> String {
    env(API_ENV).unwrap_or_else(|| API.into())
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
}

/// What requests to a model service are signed with.
#[derive(Clone)]
pub enum Key {
    /// An API key, or none for a service that asks for none.
    Fixed(Option<String>),
    /// The ChatGPT sign-in, renewed as it runs out.
    Chatgpt(Arc<Account>),
}

impl Key {
    /// The key to send now.
    pub async fn get(&self) -> Result<Option<String>, ProviderError> {
        match self {
            Key::Fixed(key) => Ok(key.clone()),
            Key::Chatgpt(account) => account.access_token().await.map(Some),
        }
    }
}

impl From<Option<String>> for Key {
    fn from(key: Option<String>) -> Self {
        Key::Fixed(key)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Saved {
    /// Names this computer to OpenAI. Made once and kept.
    #[serde(default)]
    host_id: String,
    /// The client OpenAI issued to Iris for this account. It outlives a
    /// sign-out, so that signing in again does not register the app twice.
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    tokens: Option<Tokens>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    id_token: String,
    /// When the access token ends, in Unix seconds.
    expires_at: u64,
    scope: String,
}

/// What an interface shows of the sign-in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub signed_in: bool,
    pub email: Option<String>,
}

/// One try at signing in: the page to open, and what its answer must match.
pub struct Attempt {
    pub url: String,
    redirect_uri: String,
    state: String,
    nonce: String,
    verifier: String,
    /// The client asked as, if OpenAI had issued one before.
    client_id: Option<String>,
}

/// What became of an answer the browser brought back.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The user is signed in, and the sign-in is saved.
    SignedIn,
    /// It was not the answer to this attempt: the wait goes on.
    NotOurs,
    /// OpenAI registered Iris but did not take the code that came with the
    /// registration. The way on is to ask again, as the client it issued.
    AskAgain,
}

/// Why a renewal failed.
enum Renewal {
    /// The sign-in is over: only signing in again helps.
    Ended,
    /// Worth trying again later.
    Later(String),
}

pub struct Account {
    file: PathBuf,
    issuer: String,
    /// One renewal at a time: each replaces the refresh token.
    renewing: tokio::sync::Mutex<()>,
}

impl Account {
    pub fn open(home: &Home) -> Account {
        Account {
            file: home.root().join("chatgpt.json"),
            issuer: env(ISSUER_ENV).unwrap_or_else(|| ISSUER.into()),
            renewing: tokio::sync::Mutex::default(),
        }
    }

    /// A file that is missing or cannot be read is a sign-in that is not there.
    fn load(&self) -> Saved {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn store(&self, saved: &Saved) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let failed = |error: std::io::Error| format!("{}: {error}", self.file.display());
        if let Some(dir) = self.file.parent() {
            crate::home::create_private_dir(dir).map_err(failed)?;
        }
        let text = serde_json::to_string_pretty(saved).map_err(|error| error.to_string())?;
        let draft = self.file.with_extension("json.tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&draft)
            .map_err(failed)?;
        file.write_all(text.as_bytes()).map_err(failed)?;
        std::fs::rename(&draft, &self.file).map_err(failed)
    }

    pub fn status(&self) -> Status {
        let saved = self.load();
        Status {
            signed_in: saved.tokens.is_some(),
            email: saved.email,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.issuer)
    }

    /// Sends a form to the sign-in service. Its answer is the status and body.
    async fn post(&self, path: &str, fields: &[(&str, &str)]) -> Result<(u16, String), String> {
        let url = self.url(path);
        let response = crate::transport::client(&url)?
            .post(&url)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json")
            .body(form(fields))
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|error| {
                format!("could not reach ChatGPT: {}", util::describe_error(&error))
            })?;
        let status = response.status().as_u16();
        Ok((status, response.text().await.unwrap_or_default()))
    }

    /// The token to send with a request, renewed first if it is about to end.
    pub async fn access_token(&self) -> Result<String, ProviderError> {
        let _one = self.renewing.lock().await;
        let fresh = |saved: &Saved| {
            saved
                .tokens
                .as_ref()
                .filter(|tokens| tokens.expires_at > util::unix_seconds() + RENEW_BEFORE)
                .map(|tokens| tokens.access_token.clone())
        };
        if let Some(token) = fresh(&self.load()) {
            return Ok(token);
        }
        // `iris` and `irisd` must not both spend the same refresh token.
        let _held = lock_file(self.file.with_extension("lock")).await;
        let mut saved = self.load();
        if let Some(token) = fresh(&saved) {
            return Ok(token);
        }
        let (Some(tokens), Some(client_id)) = (saved.tokens.clone(), saved.client_id.clone())
        else {
            return Err(ProviderError::fatal(SIGNED_OUT));
        };
        match self.renew(&tokens, &client_id).await {
            Ok(renewed) => {
                let token = renewed.access_token.clone();
                saved.tokens = Some(renewed);
                self.store(&saved).map_err(ProviderError::fatal)?;
                Ok(token)
            }
            Err(Renewal::Ended) => {
                saved.tokens = None;
                let _ = self.store(&saved);
                Err(ProviderError::fatal(SIGNED_OUT))
            }
            // What is left of the old token may still do.
            Err(Renewal::Later(_)) if tokens.expires_at > util::unix_seconds() + 5 => {
                Ok(tokens.access_token)
            }
            Err(Renewal::Later(why)) => Err(ProviderError::transient(why)),
        }
    }

    async fn renew(&self, tokens: &Tokens, client_id: &str) -> Result<Tokens, Renewal> {
        let (status, body) = self
            .post(
                "/api/accounts/oauth/token",
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", client_id),
                    ("refresh_token", &tokens.refresh_token),
                    ("resource", API),
                ],
            )
            .await
            .map_err(Renewal::Later)?;
        if (200..300).contains(&status) {
            return tokens_from(&body, Some(tokens)).map_err(Renewal::Later);
        }
        let (code, message) = refusal(&body);
        let ended = [
            "invalid_grant",
            "invalid_client",
            "invalid_refresh_token",
            "token_expired",
            "refresh_token_expired",
            "refresh_token_invalidated",
            "refresh_token_reused",
        ];
        if ended.contains(&code.as_str()) {
            Err(Renewal::Ended)
        } else {
            Err(Renewal::Later(format!(
                "could not renew the ChatGPT sign-in (HTTP {status}): {message}"
            )))
        }
    }

    /// Starts a sign-in whose answer comes to `127.0.0.1:port`.
    pub fn begin(&self, port: u16) -> Result<Attempt, String> {
        let mut saved = self.load();
        if saved.host_id.is_empty() {
            saved.host_id = format!("urn:uuid:{}", uuid()?);
            self.store(&saved)?;
        }
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let state = random_text(24)?;
        let nonce = random_text(24)?;
        let verifier = random_text(32)?;
        let challenge = base64url(digest(&SHA256, verifier.as_bytes()).as_ref());
        let mut fields = vec![(
            "client_id",
            saved.client_id.as_deref().unwrap_or(NEW_CLIENT),
        )];
        match (&saved.client_id, &saved.email) {
            (None, _) => fields.push(("agent_name_hint", APP_NAME)),
            (Some(_), Some(email)) => fields.push(("login_hint", email.as_str())),
            (Some(_), None) => {}
        }
        fields.extend([
            ("ext_agent_host_id", saved.host_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri.as_str()),
            ("scope", SCOPES),
            ("resource", API),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge_method", "S256"),
            ("code_challenge", challenge.as_str()),
        ]);
        Ok(Attempt {
            url: format!("{}?{}", self.url("/api/accounts/authorize"), form(&fields)),
            client_id: saved.client_id.clone(),
            redirect_uri,
            state,
            nonce,
            verifier,
        })
    }

    /// Takes the answer the browser brought back (the query of the callback
    /// address) and, if the user agreed, saves the sign-in.
    pub async fn finish(&self, attempt: &Attempt, query: &str) -> Result<Answer, String> {
        let answer = |name: &str| {
            reqwest::Url::parse(&format!("http://127.0.0.1/?{query}"))
                .ok()?
                .query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
                .filter(|value| !value.is_empty())
        };
        // Something else that found the port must not end the user's attempt.
        if answer("state").as_deref() != Some(attempt.state.as_str()) {
            return Ok(Answer::NotOurs);
        }
        if let Some(error) = answer("error") {
            if error == "access_denied" {
                return Err("You did not allow Iris to use your ChatGPT plan.".into());
            }
            // The client OpenAI issued may be gone: the next try asks for one.
            self.forget_client();
            let said = answer("error_description").unwrap_or_default();
            return Err(format!("ChatGPT refused the sign-in: {error} {said}")
                .trim()
                .to_string());
        }
        let registering = attempt.client_id.is_none();
        // Names only, never what they hold: enough to tell later what came back.
        let names: Vec<String> = reqwest::Url::parse(&format!("http://127.0.0.1/?{query}"))
            .map(|url| url.query_pairs().map(|(key, _)| key.into_owned()).collect())
            .unwrap_or_default();
        eprintln!(
            "irisd: ChatGPT answered a {} sign-in with: {}",
            if registering { "first" } else { "returning" },
            names.join(", ")
        );
        let code = answer("code").ok_or("ChatGPT sent no sign-in code. Try again.")?;
        let client_id = match (answer("client_id"), &attempt.client_id) {
            (Some(issued), None) if issued != NEW_CLIENT => issued,
            (None, None) | (Some(_), None) => {
                return Err("ChatGPT did not finish registering Iris. Try again.".into());
            }
            // An answer for another client does not replace the one in use.
            (Some(other), Some(ours)) if &other != ours => {
                return Err("ChatGPT answered for another app than Iris. Try again.".into());
            }
            (_, Some(ours)) => ours.clone(),
        };
        if registering {
            // Kept before the code is used: the code may be refused although the
            // registration stands, and asking again must not register Iris twice.
            let mut saved = self.load();
            saved.client_id = Some(client_id.clone());
            saved.email = None;
            saved.subject = None;
            saved.tokens = None;
            self.store(&saved)?;
        }
        let (status, body) = self
            .post(
                "/api/accounts/oauth/token",
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", &client_id),
                    ("code", &code),
                    ("code_verifier", &attempt.verifier),
                    ("redirect_uri", &attempt.redirect_uri),
                    ("resource", API),
                ],
            )
            .await?;
        if !(200..300).contains(&status) {
            let (code, message) = refusal(&body);
            // No secrets: what was refused and why, for whoever reads the log.
            eprintln!(
                "irisd: ChatGPT refused the code of a {} sign-in: HTTP {status} {code} {message}",
                if registering { "first" } else { "returning" }
            );
            if code == "invalid_client" {
                self.forget_client();
            }
            // OpenAI's own client does the same: after a registration the code
            // is not taken, and a second request as the issued client is.
            if code == "invalid_grant" && registering {
                return Ok(Answer::AskAgain);
            }
            return Err(format!(
                "ChatGPT refused the sign-in (HTTP {status}): {message}"
            ));
        }
        let mut tokens = tokens_from(&body, None)?;
        if tokens.scope.is_empty() {
            tokens.scope = answer("scope").unwrap_or_default();
        }
        if !tokens.scope.split_whitespace().any(|s| s == PLAN_SCOPE) {
            return Err(
                "ChatGPT signed you in without allowing Iris to use your plan. Try again and allow it."
                    .into(),
            );
        }
        let claims = self
            .checked_claims(&tokens.id_token, &client_id, &attempt.nonce)
            .await?;
        let mut saved = self.load();
        saved.client_id = Some(client_id);
        saved.subject = claims["sub"].as_str().map(str::to_string);
        saved.email = claims["email"].as_str().map(str::to_string);
        saved.tokens = Some(tokens);
        self.store(&saved)?;
        Ok(Answer::SignedIn)
    }

    fn forget_client(&self) {
        let mut saved = self.load();
        if saved.client_id.take().is_some() {
            saved.tokens = None;
            let _ = self.store(&saved);
        }
    }

    /// The claims of an ID token that is signed by the sign-in service and
    /// meant for this client and this attempt.
    async fn checked_claims(
        &self,
        token: &str,
        client_id: &str,
        nonce: &str,
    ) -> Result<Value, String> {
        let bad = || "ChatGPT sent a sign-in that cannot be checked. Try again.".to_string();
        let parts: Vec<&str> = token.split('.').collect();
        let [head, body, signature] = parts[..] else {
            return Err(bad());
        };
        let json =
            |part: &str| -> Option<Value> { serde_json::from_slice(&unbase64url(part)?).ok() };
        let (header, claims) = json(head).zip(json(body)).ok_or_else(bad)?;
        let signature = unbase64url(signature).ok_or_else(bad)?;
        let meant_for_us = match &claims["aud"] {
            Value::String(audience) => audience == client_id,
            Value::Array(list) => list.iter().any(|audience| audience == client_id),
            _ => false,
        };
        let ok = header["alg"] == "RS256"
            && claims["iss"] == self.issuer.as_str()
            && meant_for_us
            && claims["nonce"] == nonce
            && claims["exp"]
                .as_u64()
                .is_some_and(|end| end + 60 > util::unix_seconds());
        if !ok {
            return Err(bad());
        }
        let url = self.url("/.well-known/jwks.json");
        let keys: Value = crate::transport::client(&url)?
            .get(&url)
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|error| format!("could not reach ChatGPT: {}", util::describe_error(&error)))?
            .text()
            .await
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .ok_or_else(bad)?;
        let signed = format!("{head}.{body}");
        let by_one_of_them = keys["keys"].as_array().is_some_and(|keys| {
            keys.iter()
                .filter(|key| key["kty"] == "RSA")
                .filter(|key| header["kid"].is_null() || key["kid"] == header["kid"])
                .filter_map(|key| {
                    Some((
                        unbase64url(key["n"].as_str()?)?,
                        unbase64url(key["e"].as_str()?)?,
                    ))
                })
                .any(|(n, e)| {
                    RsaPublicKeyComponents { n, e }
                        .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
                        .is_ok()
                })
        });
        if by_one_of_them {
            Ok(claims)
        } else {
            Err(bad())
        }
    }

    /// Signs out here and tells OpenAI. `false` if it could not be told: the
    /// sign-in is gone from this computer all the same.
    pub async fn sign_out(&self) -> Result<bool, String> {
        let _one = self.renewing.lock().await;
        let mut saved = self.load();
        let mut told = true;
        if let (Some(tokens), Some(client_id)) = (&saved.tokens, &saved.client_id) {
            told = self.revoke(&tokens.refresh_token, client_id).await;
        }
        saved.tokens = None;
        self.store(&saved)?;
        Ok(told)
    }

    async fn revoke(&self, refresh_token: &str, client_id: &str) -> bool {
        let fields = [
            ("token", refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", client_id),
        ];
        for wait in [0, 500, 1500] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            match self.post("/api/accounts/oauth/revoke", &fields).await {
                Ok((status, _)) if (200..300).contains(&status) => return true,
                // Asking again would be refused the same way.
                Ok((status, _)) if (400..500).contains(&status) => return false,
                _ => {}
            }
        }
        false
    }
}

/// What the token address answered, with what it left out taken from `before`.
fn tokens_from(body: &str, before: Option<&Tokens>) -> Result<Tokens, String> {
    let body: Value = serde_json::from_str(body)
        .map_err(|_| "ChatGPT answered the sign-in with something unreadable".to_string())?;
    let field = |name: &str, old: Option<&String>| {
        body[name]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| old.cloned())
            .ok_or_else(|| format!("ChatGPT answered the sign-in without `{name}`"))
    };
    Ok(Tokens {
        access_token: field("access_token", None)?,
        refresh_token: field("refresh_token", before.map(|t| &t.refresh_token))?,
        id_token: field("id_token", before.map(|t| &t.id_token))?,
        expires_at: util::unix_seconds() + body["expires_in"].as_u64().unwrap_or(3600),
        scope: body["scope"]
            .as_str()
            .map(str::to_string)
            .or_else(|| before.map(|t| t.scope.clone()))
            .unwrap_or_default(),
    })
}

/// The code and the words of a refusal, in either shape OpenAI answers with.
fn refusal(body: &str) -> (String, String) {
    let parsed: Value = serde_json::from_str(body).unwrap_or_default();
    let text = |value: &Value| value.as_str().map(str::to_string);
    let error = &parsed["error"];
    let code = text(error)
        .or_else(|| text(&error["code"]))
        .or_else(|| text(&parsed["code"]))
        .unwrap_or_default();
    let message = text(&parsed["error_description"])
        .or_else(|| text(&error["message"]))
        .or_else(|| text(&parsed["detail"]))
        .unwrap_or_else(|| code.clone());
    let message: String = message.chars().take(300).collect();
    (code, message)
}

/// `fields` as a query or a form body.
fn form(fields: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://127.0.0.1/").expect("a fixed address");
    url.query_pairs_mut().extend_pairs(fields);
    url.query().unwrap_or_default().to_string()
}

fn base64url(bytes: &[u8]) -> String {
    util::base64(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

fn unbase64url(text: &str) -> Option<Vec<u8>> {
    util::decode_base64(&text.replace('-', "+").replace('_', "/"))
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "this computer gave no random numbers".to_string())?;
    Ok(bytes)
}

/// Text that cannot be guessed, made of `bytes` random bytes.
fn random_text(bytes: usize) -> Result<String, String> {
    let all = random::<32>()?;
    Ok(base64url(&all[..bytes.min(32)]))
}

fn uuid() -> Result<String, String> {
    let mut b = random::<16>()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Held while the sign-in is renewed. Closing the file lets go of it.
async fn lock_file(path: PathBuf) -> Option<std::fs::File> {
    tokio::task::spawn_blocking(move || {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;

        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .ok()?;
        (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(file)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(dir: &std::path::Path) -> Account {
        Account {
            file: dir.join("chatgpt.json"),
            issuer: ISSUER.into(),
            renewing: tokio::sync::Mutex::default(),
        }
    }

    fn asked(url: &str, name: &str) -> Option<String> {
        reqwest::Url::parse(url)
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    }

    #[test]
    fn the_first_sign_in_registers_and_later_ones_name_the_issued_client() {
        let dir = tempfile::tempdir().unwrap();
        let account = account(dir.path());
        let first = account.begin(1455).unwrap();
        assert!(
            first
                .url
                .starts_with("https://auth.openai.com/api/accounts/authorize?")
        );
        assert_eq!(asked(&first.url, "client_id").as_deref(), Some(NEW_CLIENT));
        assert_eq!(
            asked(&first.url, "agent_name_hint").as_deref(),
            Some("Iris")
        );
        assert_eq!(
            asked(&first.url, "redirect_uri").as_deref(),
            Some("http://127.0.0.1:1455/auth/callback")
        );
        assert_eq!(asked(&first.url, "resource").as_deref(), Some(API));
        assert_eq!(asked(&first.url, "scope").as_deref(), Some(SCOPES));
        assert_eq!(
            asked(&first.url, "code_challenge_method").as_deref(),
            Some("S256")
        );
        let challenge = base64url(digest(&SHA256, first.verifier.as_bytes()).as_ref());
        assert_eq!(asked(&first.url, "code_challenge"), Some(challenge));
        let host = asked(&first.url, "ext_agent_host_id").unwrap();
        assert!(host.starts_with("urn:uuid:") && host.len() == 45, "{host}");

        let mut saved = account.load();
        saved.client_id = Some("oaiapp_1".into());
        saved.email = Some("me@example.com".into());
        account.store(&saved).unwrap();
        let again = account.begin(50000).unwrap();
        assert_eq!(asked(&again.url, "client_id").as_deref(), Some("oaiapp_1"));
        assert_eq!(asked(&again.url, "agent_name_hint"), None);
        assert_eq!(
            asked(&again.url, "login_hint").as_deref(),
            Some("me@example.com")
        );
        // The computer keeps its name; every attempt has its own secrets.
        assert_eq!(asked(&again.url, "ext_agent_host_id"), Some(host));
        assert_ne!(asked(&again.url, "state"), asked(&first.url, "state"));
    }

    #[test]
    fn the_file_is_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let account = account(dir.path());
        assert_eq!(account.status(), Status::default());
        account.begin(1455).unwrap();
        let mode = std::fs::metadata(&account.file)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn an_answer_for_another_attempt_or_a_refusal_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let account = account(dir.path());
        let attempt = account.begin(1455).unwrap();
        // Something else on the port is passed over: the attempt goes on.
        let other = account.finish(&attempt, "code=abc&state=not-ours").await;
        assert_eq!(other, Ok(Answer::NotOurs));
        let ours = |rest: &str| format!("state={}&{rest}", attempt.state);
        let denied = account.finish(&attempt, &ours("error=access_denied")).await;
        assert!(denied.unwrap_err().contains("did not allow"));
        // A registration must come back with the client OpenAI issued.
        for unfinished in ["code=abc", "code=abc&client_id=dynamic_agent_client"] {
            let refused = account.finish(&attempt, &ours(unfinished)).await;
            assert!(refused.unwrap_err().contains("did not finish registering"));
        }
        assert!(!account.status().signed_in);
        assert!(account.load().client_id.is_none());
    }

    #[test]
    fn refusals_are_read_in_both_shapes() {
        let oauth = r#"{"error":"invalid_grant","error_description":"gone"}"#;
        assert_eq!(refusal(oauth), ("invalid_grant".into(), "gone".into()));
        let api = r#"{"error":{"code":"refresh_token_reused","message":"used"}}"#;
        assert_eq!(refusal(api), ("refresh_token_reused".into(), "used".into()));
        assert_eq!(refusal(r#"{"detail":"no"}"#), (String::new(), "no".into()));
    }

    #[test]
    fn a_renewal_keeps_what_the_answer_leaves_out() {
        let old = Tokens {
            access_token: "a1".into(),
            refresh_token: "r1".into(),
            id_token: "i1".into(),
            expires_at: 0,
            scope: "openid".into(),
        };
        let new = tokens_from(
            r#"{"access_token":"a2","refresh_token":"r2","expires_in":60}"#,
            Some(&old),
        )
        .unwrap();
        assert_eq!(
            (new.access_token.as_str(), new.refresh_token.as_str()),
            ("a2", "r2")
        );
        assert_eq!(
            (new.id_token.as_str(), new.scope.as_str()),
            ("i1", "openid")
        );
        assert!(tokens_from(r#"{"access_token":"a2"}"#, None).is_err());
    }
}
