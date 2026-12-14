//! The gateway's REST surface for the agent's own things: its skills, its memory and identity
//! files, its config.yaml, and the files of a conversation's workspace. One [`Api`] call is one
//! HTTP request; the answer goes back to the interface as JSON.

use serde_json::{json, Value};

/// One request the interface can make.
#[derive(Debug, Clone, PartialEq)]
pub enum Api {
    /// `[{name, description, category, enabled, provenance, …}]`
    Skills,
    SkillToggle {
        name: String,
        enabled: bool,
    },
    /// `{name, content, path}`: the skill's SKILL.md.
    SkillRead {
        name: String,
    },
    /// Write a skill's SKILL.md (`create`: a new skill).
    SkillSave {
        name: String,
        content: String,
        create: bool,
    },
    /// Archive a skill (restorable with `hermes curator restore`).
    SkillDelete {
        name: String,
    },
    /// `{text, binary, truncated, byteSize, language, path}`
    ReadText {
        path: String,
    },
    WriteText {
        path: String,
        content: String,
    },
    /// `{entries: [{name, path, isDirectory}], error?}`
    ListDir {
        path: String,
    },
    Rename {
        path: String,
        name: String,
    },
    Delete {
        path: String,
    },
    Mkdir {
        path: String,
    },
    /// `{yaml, path}`
    ConfigRead,
    ConfigWrite {
        yaml: String,
    },
    /// `{cwd}`-ish: where a new conversation would work.
    DefaultCwd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

fn q(v: &str) -> String {
    crate::util::encode_component(v)
}

/// The request a call makes: method, path with its query, and JSON body. `profile` scopes it to
/// one agent (Hermes profile).
pub fn route(call: &Api, profile: Option<&str>) -> (Method, String, Option<Value>) {
    let scope = |path: &str| match profile {
        Some(p) if !p.is_empty() => format!("{path}{}profile={}", if path.contains('?') { "&" } else { "?" }, q(p)),
        _ => path.to_string(),
    };
    let with_profile = |mut body: Value| {
        if let Some(p) = profile.filter(|p| !p.is_empty()) {
            body["profile"] = json!(p);
        }
        body
    };
    match call {
        Api::Skills => (Method::Get, scope("/api/skills"), None),
        Api::SkillToggle { name, enabled } => (Method::Put, scope("/api/skills/toggle"), Some(with_profile(json!({"name": name, "enabled": enabled})))),
        Api::SkillRead { name } => (Method::Get, scope(&format!("/api/skills/content?name={}", q(name))), None),
        Api::SkillSave { name, content, create: true } => (Method::Post, scope("/api/skills"), Some(with_profile(json!({"name": name, "content": content})))),
        Api::SkillSave { name, content, create: false } => {
            (Method::Put, scope("/api/skills/content"), Some(with_profile(json!({"name": name, "content": content}))))
        }
        Api::SkillDelete { name } => (Method::Delete, scope("/api/learning/node"), Some(with_profile(json!({"id": name})))),
        Api::ReadText { path } => (Method::Get, scope(&format!("/api/fs/read-text?path={}", q(path))), None),
        Api::WriteText { path, content } => (Method::Post, scope("/api/fs/write-text"), Some(json!({"path": path, "content": content}))),
        Api::ListDir { path } => (Method::Get, scope(&format!("/api/fs/list?path={}", q(path))), None),
        Api::Rename { path, name } => (Method::Post, scope("/api/fs/rename"), Some(json!({"path": path, "name": name}))),
        Api::Delete { path } => (Method::Delete, "/api/files".to_string(), Some(json!({"path": path, "recursive": true}))),
        Api::Mkdir { path } => (Method::Post, "/api/files/mkdir".to_string(), Some(json!({"path": path}))),
        Api::ConfigRead => (Method::Get, scope("/api/config/raw"), None),
        Api::ConfigWrite { yaml } => (Method::Put, scope("/api/config/raw"), Some(with_profile(json!({"yaml_text": yaml})))),
        Api::DefaultCwd => (Method::Get, scope("/api/fs/default-cwd"), None),
    }
}

/// What a refused request says: the server's `detail`, else its status.
pub fn refusal(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body).ok().and_then(|v| {
        v.get("detail").map(|d| match d {
            Value::String(s) => s.clone(),
            other => other.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| other.to_string()),
        })
    });
    match detail {
        Some(d) if !d.is_empty() => d,
        _ => format!("HTTP {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_scoped_to_the_agent() {
        let (m, path, body) = route(&Api::SkillToggle { name: "git".into(), enabled: false }, Some("echo"));
        assert_eq!(m, Method::Put);
        assert_eq!(path, "/api/skills/toggle?profile=echo");
        assert_eq!(body.unwrap(), json!({"name": "git", "enabled": false, "profile": "echo"}));

        let (m, path, _) = route(&Api::ReadText { path: "/h/.hermes/memories/MEMORY.md".into() }, Some("echo"));
        assert_eq!(m, Method::Get);
        assert_eq!(path, "/api/fs/read-text?path=%2Fh%2F.hermes%2Fmemories%2FMEMORY.md&profile=echo");

        let (m, path, body) = route(&Api::SkillDelete { name: "old".into() }, None);
        assert_eq!((m, path.as_str()), (Method::Delete, "/api/learning/node"));
        assert_eq!(body.unwrap(), json!({"id": "old"}));

        let (_, path, body) = route(&Api::ConfigWrite { yaml: "a: 1".into() }, Some("default"));
        assert_eq!(path, "/api/config/raw?profile=default");
        assert_eq!(body.unwrap()["yaml_text"], "a: 1");
    }

    #[test]
    fn refusals_read_the_detail() {
        assert_eq!(refusal(404, r#"{"detail": "Skill 'x' not found."}"#), "Skill 'x' not found.");
        assert_eq!(refusal(500, "oops"), "HTTP 500");
    }
}
