//! The sign-in calls against a stand-in gateway that answers the way the real routes do
//! (`hermes_cli/dashboard_auth/routes.py`): status probe, the native PKCE password flow,
//! refresh, WebSocket tickets.

use hermes_core::auth::{self, AuthError};
use hermes_core::util::pkce_challenge;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn body(req: &Request) -> Value {
    serde_json::from_slice(&req.body).unwrap_or(Value::Null)
}

#[tokio::test]
async fn probe_reads_the_gate_and_its_providers() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/status"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"version": "1.0.3", "auth_required": true, "auth_providers": ["basic", "session-token"]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/auth/providers"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"providers": [{"name": "basic", "display_name": "Username and password", "supports_password": true}]})),
        )
        .mount(&server)
        .await;

    let probe = auth::probe(&auth::http_client(false), &server.uri()).await.unwrap();
    assert!(probe.auth_required);
    assert!(probe.token_auth);
    assert_eq!(probe.version, "1.0.3");
    assert_eq!(probe.providers.len(), 1);
    assert!(probe.providers[0].password);
    assert_eq!(probe.providers[0].display_name, "Username and password");
}

#[tokio::test]
async fn probe_falls_back_to_the_status_names_and_rejects_strangers() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": "0.9", "auth_required": true, "auth_providers": ["nous", "basic"]})))
        .mount(&server)
        .await;
    let probe = auth::probe(&auth::http_client(false), &server.uri()).await.unwrap();
    let names: Vec<(&str, bool)> = probe.providers.iter().map(|p| (p.name.as_str(), p.password)).collect();
    assert_eq!(names, vec![("nous", false), ("basic", true)]);
    assert!(!probe.token_auth);

    // Something that answers HTTP but is not a gateway.
    let other = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/status")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"hello": "world"}))).mount(&other).await;
    assert!(auth::probe(&auth::http_client(false), &other.uri()).await.is_err());
    let nothing = MockServer::start().await;
    assert!(auth::probe(&auth::http_client(false), &nothing.uri()).await.is_err());
}

#[tokio::test]
async fn password_sign_in_runs_the_native_flow() {
    let server = MockServer::start().await;
    let seen: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));

    let authorize_seen = seen.clone();
    Mock::given(method("GET"))
        .and(path("/auth/native/authorize"))
        .respond_with(move |req: &Request| {
            let query: HashMap<String, String> = req.url.query_pairs().into_owned().collect();
            let ok = query.get("code_challenge_method").map(String::as_str) == Some("S256")
                && query.get("provider").map(String::as_str) == Some("basic")
                && query.get("redirect_uri").map(|r| r.starts_with("http://127.0.0.1:")).unwrap_or(false);
            if !ok {
                return ResponseTemplate::new(400).set_body_json(json!({"detail": "bad authorize request"}));
            }
            *authorize_seen.lock().unwrap() = query;
            ResponseTemplate::new(302)
                .insert_header("location", "/login")
                .insert_header("set-cookie", "hermes_session_pkce=pending123; Path=/; HttpOnly; SameSite=Lax")
        })
        .mount(&server)
        .await;

    let login_seen = seen.clone();
    Mock::given(method("POST"))
        .and(path("/auth/password-login"))
        .respond_with(move |req: &Request| {
            let cookie = req.headers.get("cookie").and_then(|v| v.to_str().ok()).unwrap_or("");
            if !cookie.contains("hermes_session_pkce=pending123") {
                return ResponseTemplate::new(400).set_body_json(json!({"detail": "no pending native sign-in"}));
            }
            let b = body(req);
            if b["provider"] != "basic" || b["username"] != "admin" || b["password"] != "s3cret" {
                return ResponseTemplate::new(401).set_body_json(json!({"detail": "Invalid credentials"}));
            }
            let state = login_seen.lock().unwrap().get("state").cloned().unwrap_or_default();
            ResponseTemplate::new(200).set_body_json(json!({"ok": true, "next": format!("http://127.0.0.1:53682/callback?code=one-time&state={state}")}))
        })
        .mount(&server)
        .await;

    let token_seen = seen.clone();
    Mock::given(method("POST"))
        .and(path("/auth/native/token"))
        .respond_with(move |req: &Request| {
            let b = body(req);
            let challenge = token_seen.lock().unwrap().get("code_challenge").cloned().unwrap_or_default();
            let verifier = b["code_verifier"].as_str().unwrap_or("");
            if b["code"] != "one-time" || pkce_challenge(verifier) != challenge {
                return ResponseTemplate::new(400).set_body_json(json!({"detail": "Invalid or expired authorization code."}));
            }
            ResponseTemplate::new(200).set_body_json(json!({"access_token": "at-1", "refresh_token": "rt-1", "token_type": "Bearer", "expires_at": 4102444800.0, "provider": "basic", "user_id": "admin"}))
        })
        .mount(&server)
        .await;

    let tokens = auth::password_login(&server.uri(), "basic", "admin", "s3cret").await.unwrap();
    assert_eq!(tokens.access_token, "at-1");
    assert_eq!(tokens.refresh_token, "rt-1");
    assert_eq!(tokens.user_id, "admin");

    let err = auth::password_login(&server.uri(), "basic", "admin", "wrong").await.unwrap_err();
    assert_eq!(err, "Wrong username or password");
}

#[tokio::test]
async fn tickets_and_refresh_tell_expired_from_unavailable() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/auth/ws-ticket"))
        .respond_with(|req: &Request| {
            let bearer = req.headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
            match bearer {
                "Bearer good" => ResponseTemplate::new(200).set_body_json(json!({"ticket": "tk-1", "ttl_seconds": 30})),
                "Bearer flaky" => ResponseTemplate::new(503).set_body_json(json!({"detail": "provider unreachable"})),
                _ => ResponseTemplate::new(401).set_body_json(json!({"error": "unauthenticated"})),
            }
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/native/refresh"))
        .respond_with(|req: &Request| {
            let b = body(req);
            if b["refresh_token"] == "rt-good" {
                // No rotated refresh token in the answer: the client keeps the one it has.
                ResponseTemplate::new(200).set_body_json(
                    json!({"access_token": "at-2", "refresh_token": "", "token_type": "Bearer", "expires_at": 99.0, "provider": "", "user_id": "admin"}),
                )
            } else {
                ResponseTemplate::new(401).set_body_json(json!({"error": "session_expired"}))
            }
        })
        .mount(&server)
        .await;

    let http = auth::http_client(false);
    assert_eq!(auth::ws_ticket(&http, &server.uri(), "good").await.unwrap(), "tk-1");
    assert!(matches!(auth::ws_ticket(&http, &server.uri(), "stale").await, Err(AuthError::Expired(_))));
    match auth::ws_ticket(&http, &server.uri(), "flaky").await {
        Err(AuthError::Unavailable(message)) => assert_eq!(message, "provider unreachable"),
        other => panic!("unexpected {other:?}"),
    }

    let tokens = auth::refresh(&http, &server.uri(), "rt-good", "basic").await.unwrap();
    assert_eq!(tokens.access_token, "at-2");
    assert_eq!(tokens.refresh_token, "rt-good");
    assert_eq!(tokens.provider, "basic");
    assert!(matches!(auth::refresh(&http, &server.uri(), "rt-old", "basic").await, Err(AuthError::Expired(_))));
}
