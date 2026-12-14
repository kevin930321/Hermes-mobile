//! Signing in to a Hermes gateway's Webapp listener, the way a native client does.
//!
//! * `GET /api/status` says whether the sign-in gate is on and which providers it offers.
//! * A username/password provider is driven through the RFC 8252 native flow without a
//!   browser: `/auth/native/authorize` (PKCE) → `/auth/password-login` → `/auth/native/token`.
//! * Any interactive provider (Nous Portal, OIDC) is driven through the system browser, with a
//!   loopback listener in this process receiving the redirect.
//! * A deployment session token needs no exchange; it is verified with `GET /api/auth/me`.
//!
//! The bearer tokens this yields authenticate REST calls and mint the one-use tickets the
//! WebSocket upgrade takes (`POST /api/auth/ws-ticket`).

use crate::util::{encode_component, now_secs, pkce_pair, query_param, random_token};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const USER_AGENT: &str = concat!("hermes-mobile/", env!("CARGO_PKG_VERSION"));
/// The redirect a password sign-in names. Nothing listens there and nothing is sent there: the
/// gateway only hands the address back with the one-time code attached.
const PASSWORD_REDIRECT: &str = "http://127.0.0.1:53682/callback";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Provider {
    pub name: String,
    pub display_name: String,
    pub password: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Probe {
    pub base_url: String,
    pub auth_required: bool,
    pub providers: Vec<Provider>,
    /// The gateway accepts a provisioned session token.
    pub token_auth: bool,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: f64,
    pub provider: String,
    pub user_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AuthError {
    /// The credential is no longer accepted: sign in again.
    Expired(String),
    /// The gateway could not be reached, or answered something that is not a verdict.
    Unavailable(String),
}

impl AuthError {
    pub fn message(&self) -> &str {
        match self {
            AuthError::Expired(m) | AuthError::Unavailable(m) => m,
        }
    }
}

pub fn http_client(cookies: bool) -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .cookie_store(cookies)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .user_agent(USER_AGENT)
        .build()
        .expect("the HTTP client's static configuration is valid")
}

fn network_message(base: &str, err: &reqwest::Error) -> String {
    let host = crate::util::host_label(base);
    if err.is_timeout() {
        format!("{host} did not answer in time")
    } else if err.is_connect() {
        format!("Could not reach {host}. Check the address and that the gateway's Webapp is on.")
    } else {
        format!("Could not talk to {host}: {err}")
    }
}

/// The `detail` (or `error`) of a JSON error body, else a line naming the status.
async fn error_detail(resp: reqwest::Response) -> String {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if let Ok(v) = serde_json::from_str::<Value>(&body) {
        for key in ["detail", "error", "message"] {
            if let Some(t) = v.get(key).and_then(Value::as_str) {
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    format!("The gateway answered {status}")
}

/// Ask a gateway how it wants this client to sign in.
pub async fn probe(http: &reqwest::Client, base: &str) -> Result<Probe, String> {
    let resp = http.get(format!("{base}/api/status")).send().await.map_err(|e| network_message(base, &e))?;
    if !resp.status().is_success() {
        return Err(format!("{} answered {} — is this a Hermes gateway's Webapp address?", crate::util::host_label(base), resp.status()));
    }
    let status: Value = resp.json().await.map_err(|_| format!("{} is not a Hermes gateway (unexpected answer)", crate::util::host_label(base)))?;
    if status.get("auth_required").is_none() && status.get("version").is_none() {
        return Err(format!("{} is not a Hermes gateway (unexpected answer)", crate::util::host_label(base)));
    }
    let auth_required = status.get("auth_required").and_then(Value::as_bool).unwrap_or(false);
    let names: Vec<String> =
        status.get("auth_providers").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let token_auth = names.iter().any(|n| n == "session-token");

    // The interactive providers, with whether each takes a password. Older gateways lack the
    // route; the provider names from the status then stand in.
    let mut providers: Vec<Provider> = Vec::new();
    if let Ok(resp) = http.get(format!("{base}/api/auth/providers")).send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(list) = v.get("providers").and_then(Value::as_array) {
                    for p in list {
                        let name = p.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let display = p.get("display_name").and_then(Value::as_str).unwrap_or(&name).to_string();
                        providers.push(Provider {
                            name,
                            display_name: display,
                            password: p.get("supports_password").and_then(Value::as_bool).unwrap_or(false),
                        });
                    }
                }
            }
        }
    }
    if providers.is_empty() {
        for name in names.iter().filter(|n| n.as_str() != "session-token" && n.as_str() != "drain") {
            let password = name == "basic";
            let display_name = match name.as_str() {
                "basic" => "Username and password".to_string(),
                "nous" => "Nous Research".to_string(),
                other => other.to_string(),
            };
            providers.push(Provider { name: name.clone(), display_name, password });
        }
    }
    Ok(Probe {
        base_url: base.to_string(),
        auth_required,
        providers,
        token_auth,
        version: status.get("version").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

fn parse_tokens(v: &Value) -> Result<Tokens, String> {
    let access = v.get("access_token").and_then(Value::as_str).unwrap_or("");
    if access.is_empty() {
        return Err("The gateway did not return an access token".into());
    }
    Ok(Tokens {
        access_token: access.to_string(),
        refresh_token: v.get("refresh_token").and_then(Value::as_str).unwrap_or("").to_string(),
        expires_at: v.get("expires_at").and_then(Value::as_f64).unwrap_or(0.0),
        provider: v.get("provider").and_then(Value::as_str).unwrap_or("").to_string(),
        user_id: v.get("user_id").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

fn authorize_url(base: &str, provider: &str, challenge: &str, redirect: &str, state: &str) -> String {
    let mut url = format!(
        "{base}/auth/native/authorize?code_challenge={}&code_challenge_method=S256&redirect_uri={}&state={}",
        encode_component(challenge),
        encode_component(redirect),
        encode_component(state)
    );
    if !provider.is_empty() {
        url.push_str(&format!("&provider={}", encode_component(provider)));
    }
    url
}

async fn redeem_code(http: &reqwest::Client, base: &str, code: &str, verifier: &str) -> Result<Tokens, String> {
    let resp = http
        .post(format!("{base}/auth/native/token"))
        .json(&json!({"code": code, "code_verifier": verifier}))
        .send()
        .await
        .map_err(|e| network_message(base, &e))?;
    if !resp.status().is_success() {
        return Err(error_detail(resp).await);
    }
    parse_tokens(&resp.json::<Value>().await.map_err(|e| e.to_string())?)
}

/// Sign in with a username and password, entirely in-process.
pub async fn password_login(base: &str, provider: &str, username: &str, password: &str) -> Result<Tokens, String> {
    // The gateway keeps the pending sign-in in a cookie between the two calls.
    let http = http_client(true);
    let (verifier, challenge) = pkce_pair();
    let state = random_token();
    let resp = http.get(authorize_url(base, provider, &challenge, PASSWORD_REDIRECT, &state)).send().await.map_err(|e| network_message(base, &e))?;
    let status = resp.status();
    if !(status.is_redirection() || status.is_success()) {
        return Err(error_detail(resp).await);
    }

    let resp = http
        .post(format!("{base}/auth/password-login"))
        .json(&json!({"provider": provider, "username": username, "password": password, "next": ""}))
        .send()
        .await
        .map_err(|e| network_message(base, &e))?;
    match resp.status().as_u16() {
        200 => {}
        401 => return Err("Wrong username or password".into()),
        429 => return Err("Too many sign-in attempts. Wait a minute and try again.".into()),
        _ => return Err(error_detail(resp).await),
    }
    let body: Value = resp.json().await.map_err(|e| e.to_string())?;
    let next = body.get("next").and_then(Value::as_str).unwrap_or("");
    let code = query_param(next, "code").filter(|c| !c.is_empty()).ok_or("The gateway did not complete the sign-in (no code returned)")?;
    if query_param(next, "state").as_deref() != Some(state.as_str()) {
        return Err("The sign-in answer did not match this request".into());
    }
    redeem_code(&http, base, &code, &verifier).await
}

/// A browser sign-in in progress: the loopback listener that will receive the redirect.
pub struct BrowserLogin {
    listener: tokio::net::TcpListener,
    verifier: String,
    state: String,
    base: String,
    /// What to open in the system browser.
    pub url: String,
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>Hermes</title><body style='margin:0;display:grid;place-items:center;height:100vh;background:#0a0a1a;color:#f2f2f2;font:16px system-ui'><div style='text-align:center'><div style='font-size:28px;margin-bottom:8px'>Signed in</div><div style='opacity:.7'>Return to Hermes.</div></div>";

impl BrowserLogin {
    pub async fn start(base: &str, provider: &str) -> Result<Self, String> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| format!("Could not open a local port for the sign-in: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let (verifier, challenge) = pkce_pair();
        let state = random_token();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let url = authorize_url(base, provider, &challenge, &redirect, &state);
        Ok(BrowserLogin { listener, verifier, state, base: base.to_string(), url })
    }

    /// Wait for the browser to come back with the code, then redeem it.
    pub async fn finish(self, http: &reqwest::Client) -> Result<Tokens, String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
        loop {
            let (mut stream, _) = tokio::time::timeout_at(deadline, self.listener.accept())
                .await
                .map_err(|_| "The browser sign-in was not completed in time".to_string())?
                .map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 8192];
            let mut len = 0;
            // Read the request head; the target line is all that is needed.
            while len < buf.len() {
                match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf[len..])).await {
                    Ok(Ok(n)) if n > 0 => {
                        len += n;
                        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&buf[..len]).into_owned();
            let target = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
            let code = query_param(&target, "code").filter(|c| !c.is_empty());
            let matches = query_param(&target, "state").as_deref() == Some(self.state.as_str());
            let (status, page) = if code.is_some() && matches { ("200 OK", DONE_PAGE) } else { ("404 Not Found", "Not found") };
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{page}", page.len());
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.shutdown().await;
            // Anything else that reaches the port (a favicon fetch, a stray probe) is ignored.
            if let (Some(code), true) = (code, matches) {
                return redeem_code(http, &self.base, &code, &self.verifier).await;
            }
        }
    }
}

/// Trade a refresh token for a fresh pair.
pub async fn refresh(http: &reqwest::Client, base: &str, refresh_token: &str, provider: &str) -> Result<Tokens, AuthError> {
    let resp = http
        .post(format!("{base}/auth/native/refresh"))
        .json(&json!({"refresh_token": refresh_token, "provider": provider}))
        .send()
        .await
        .map_err(|e| AuthError::Unavailable(network_message(base, &e)))?;
    let status = resp.status().as_u16();
    if status == 401 || status == 400 {
        return Err(AuthError::Expired("Your sign-in has expired".into()));
    }
    if !resp.status().is_success() {
        return Err(AuthError::Unavailable(error_detail(resp).await));
    }
    let v: Value = resp.json().await.map_err(|e| AuthError::Unavailable(e.to_string()))?;
    let mut tokens = parse_tokens(&v).map_err(AuthError::Unavailable)?;
    if tokens.refresh_token.is_empty() {
        tokens.refresh_token = refresh_token.to_string();
    }
    if tokens.provider.is_empty() {
        tokens.provider = provider.to_string();
    }
    Ok(tokens)
}

/// Mint the one-use ticket a WebSocket upgrade presents.
pub async fn ws_ticket(http: &reqwest::Client, base: &str, bearer: &str) -> Result<String, AuthError> {
    let resp =
        http.post(format!("{base}/api/auth/ws-ticket")).bearer_auth(bearer).send().await.map_err(|e| AuthError::Unavailable(network_message(base, &e)))?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 {
        return Err(AuthError::Expired("Your sign-in has expired".into()));
    }
    if !resp.status().is_success() {
        return Err(AuthError::Unavailable(error_detail(resp).await));
    }
    let v: Value = resp.json().await.map_err(|e| AuthError::Unavailable(e.to_string()))?;
    match v.get("ticket").and_then(Value::as_str) {
        Some(t) if !t.is_empty() => Ok(t.to_string()),
        _ => Err(AuthError::Unavailable("The gateway did not return a connection ticket".into())),
    }
}

/// Check a bearer credential (a session token, or an access token) and name who it signs in.
pub async fn who_am_i(http: &reqwest::Client, base: &str, bearer: &str) -> Result<String, AuthError> {
    let resp = http
        .get(format!("{base}/api/auth/me"))
        .bearer_auth(bearer)
        .header("X-Hermes-Session-Token", bearer)
        .send()
        .await
        .map_err(|e| AuthError::Unavailable(network_message(base, &e)))?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 {
        return Err(AuthError::Expired("The gateway did not accept that token".into()));
    }
    if !resp.status().is_success() {
        return Err(AuthError::Unavailable(error_detail(resp).await));
    }
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let name = ["display_name", "email", "user_id"].iter().find_map(|k| v.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()));
    Ok(name.unwrap_or("").to_string())
}

/// Whether an access token should be renewed before use (it expires within two minutes).
pub fn needs_refresh(expires_at: f64) -> bool {
    expires_at > 0.0 && expires_at - now_secs() < 120.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorize_url_carries_the_pkce_request() {
        let url = authorize_url("http://box:9120", "basic", "ch+all/enge", "http://127.0.0.1:5000/callback", "st");
        assert_eq!(
            url,
            "http://box:9120/auth/native/authorize?code_challenge=ch%2Ball%2Fenge&code_challenge_method=S256&redirect_uri=http%3A%2F%2F127.0.0.1%3A5000%2Fcallback&state=st&provider=basic"
        );
        assert!(!authorize_url("http://box", "", "c", "r", "s").contains("provider="));
    }

    #[test]
    fn refresh_window() {
        assert!(!needs_refresh(0.0));
        assert!(needs_refresh(now_secs() + 30.0));
        assert!(needs_refresh(now_secs() - 30.0));
        assert!(!needs_refresh(now_secs() + 3600.0));
    }

    #[test]
    fn token_payload() {
        let t = parse_tokens(
            &json!({"access_token": "a", "refresh_token": "r", "token_type": "Bearer", "expires_at": 12.5, "provider": "basic", "user_id": "admin"}),
        )
        .unwrap();
        assert_eq!(t, Tokens { access_token: "a".into(), refresh_token: "r".into(), expires_at: 12.5, provider: "basic".into(), user_id: "admin".into() });
        assert!(parse_tokens(&json!({"refresh_token": "r"})).is_err());
    }
}
