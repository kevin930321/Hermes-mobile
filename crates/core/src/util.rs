//! Small helpers shared by the client: ids, PKCE, URL shaping, relative time labels.

use base64::Engine as _;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch, as the gateway's timestamps are.
pub fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    if getrandom::getrandom(&mut buf).is_err() {
        // No OS entropy is not expected on any supported target; a clock-seeded fill keeps ids
        // unique enough for request correlation, which is all they are used for in that case.
        let mut seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
        for b in buf.iter_mut() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            *b = seed as u8;
        }
    }
    buf
}

/// A random RFC 4122 version 4 UUID in its canonical text form.
pub fn uuid_v4() -> String {
    let mut b: [u8; 16] = random_bytes();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", h[0..4].concat(), h[4..6].concat(), h[6..8].concat(), h[8..10].concat(), h[10..16].concat())
}

pub fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A PKCE pair: `(verifier, S256 challenge)`.
pub fn pkce_pair() -> (String, String) {
    let verifier = base64url(&random_bytes::<32>());
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

pub fn pkce_challenge(verifier: &str) -> String {
    base64url(&Sha256::digest(verifier.as_bytes()))
}

pub fn random_token() -> String {
    base64url(&random_bytes::<18>())
}

/// Percent-encode a query component (RFC 3986 unreserved characters pass through).
pub fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' && i + 3 <= bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b == b'+' { b' ' } else { b });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The value of one query parameter of a request target such as `/callback?code=a&state=b`.
pub fn query_param(target: &str, name: &str) -> Option<String> {
    let query = target.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (k == name).then(|| decode_component(v))
    })
}

/// Turn what a person types into a gateway base URL: add a scheme when there is none, drop a
/// trailing slash and any `/login`-style page the address bar may have carried.
///
/// Without a scheme, plain `http://` is assumed: a Hermes gateway on a LAN or tailnet address is
/// the common case, and an HTTPS host is normally pasted with its scheme.
pub fn normalize_base_url(input: &str) -> Result<String, String> {
    let mut s = input.trim().to_string();
    if s.is_empty() {
        return Err("Enter the gateway address".into());
    }
    if let Some(rest) = s.strip_prefix("ws://") {
        s = format!("http://{rest}");
    } else if let Some(rest) = s.strip_prefix("wss://") {
        s = format!("https://{rest}");
    }
    if !(s.starts_with("http://") || s.starts_with("https://")) {
        if s.contains("://") {
            return Err("The address must start with http:// or https://".into());
        }
        s = format!("http://{s}");
    }
    let (scheme, rest) = s.split_once("://").unwrap_or(("http", s.as_str()));
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, String::new()),
    };
    if host.is_empty() || host.contains(' ') {
        return Err("That does not look like a host name".into());
    }
    let mut path = path.trim_end_matches('/').to_string();
    for page in ["/login", "/index.html", "/api/status", "/api/ws", "/api"] {
        if let Some(stripped) = path.strip_suffix(page) {
            path = stripped.trim_end_matches('/').to_string();
        }
    }
    Ok(format!("{scheme}://{host}{path}"))
}

/// The WebSocket form of a base URL plus `/api/ws` and one optional query credential.
pub fn ws_url(base: &str, credential: Option<(&str, &str)>) -> String {
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    match credential {
        Some((key, value)) => format!("{ws}/api/ws?{key}={}", encode_component(value)),
        None => format!("{ws}/api/ws"),
    }
}

/// The host (and port) of a base URL, for labels.
pub fn host_label(base: &str) -> String {
    let rest = base.split_once("://").map(|x| x.1).unwrap_or(base);
    rest.split('/').next().unwrap_or(rest).to_string()
}

/// The sidebar's compact age label, as the webapp's: `now`, `5m`, `3h`, `16d`, `8w`, `2y`.
pub fn age_label(timestamp: f64, now: f64) -> String {
    if timestamp <= 0.0 {
        return String::new();
    }
    let secs = (now - timestamp).max(0.0);
    if secs < 60.0 {
        "now".into()
    } else if secs < 3600.0 {
        format!("{}m", (secs / 60.0) as u64)
    } else if secs < 86_400.0 {
        format!("{}h", (secs / 3600.0) as u64)
    } else if secs < 86_400.0 * 60.0 {
        format!("{}d", (secs / 86_400.0) as u64)
    } else if secs < 86_400.0 * 365.0 {
        format!("{}w", (secs / (86_400.0 * 7.0)) as u64)
    } else {
        format!("{}y", (secs / (86_400.0 * 365.0)) as u64)
    }
}

/// Clip a string to `max` characters, ending in an ellipsis when it was cut.
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_shape() {
        let id = uuid_v4();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert_ne!(id, uuid_v4());
    }

    #[test]
    fn pkce_matches_rfc7636_appendix_b() {
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let (verifier, challenge) = pkce_pair();
        assert_eq!(pkce_challenge(&verifier), challenge);
        assert!(verifier.len() >= 43);
    }

    #[test]
    fn base_url_shapes() {
        assert_eq!(normalize_base_url("192.168.1.20:9120").unwrap(), "http://192.168.1.20:9120");
        assert_eq!(normalize_base_url(" https://hermes.example.com/ ").unwrap(), "https://hermes.example.com");
        assert_eq!(normalize_base_url("https://h.example.com/hermes/login?next=/").unwrap(), "https://h.example.com/hermes");
        assert_eq!(normalize_base_url("ws://box:9120/api/ws").unwrap(), "http://box:9120");
        assert!(normalize_base_url("").is_err());
        assert!(normalize_base_url("ftp://x").is_err());
    }

    #[test]
    fn ws_urls() {
        assert_eq!(ws_url("http://a:9120", None), "ws://a:9120/api/ws");
        assert_eq!(ws_url("https://a/p", Some(("ticket", "a b/c"))), "wss://a/p/api/ws?ticket=a%20b%2Fc");
    }

    #[test]
    fn query_params() {
        assert_eq!(query_param("/callback?code=a%2Bb&state=x+y", "code").as_deref(), Some("a+b"));
        assert_eq!(query_param("/callback?code=a%2Bb&state=x+y", "state").as_deref(), Some("x y"));
        assert_eq!(query_param("/callback", "code"), None);
        assert_eq!(decode_component("100%"), "100%");
        assert_eq!(decode_component("%E4%B8%AD"), "中");
    }

    #[test]
    fn ages() {
        let now = 1_800_000_000.0;
        assert_eq!(age_label(now - 5.0, now), "now");
        assert_eq!(age_label(now - 600.0, now), "10m");
        assert_eq!(age_label(now - 7200.0, now), "2h");
        assert_eq!(age_label(now - 86_400.0 * 16.0, now), "16d");
        assert_eq!(age_label(0.0, now), "");
    }

    #[test]
    fn clipping() {
        assert_eq!(clip("hello", 10), "hello");
        assert_eq!(clip("hello world", 6), "hello…");
    }
}
