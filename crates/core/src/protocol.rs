//! Wire shapes of the gateway's JSON-RPC socket (`/api/ws`).
//!
//! Frames are JSON-RPC 2.0 text frames. The gateway sends three kinds: responses to this
//! client's requests, `event` notifications (`params` = `{type, session_id?, payload?, …}`),
//! and its own requests to the client (a string id plus a method such as `approval`).

use serde_json::{json, Value};

/// The name this client reports. Attribution only; the gateway grants nothing for it.
pub const CLIENT_NAME: &str = "hermes-mobile";

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Value,
}

impl RpcError {
    pub fn method_not_found(&self) -> bool {
        self.code == -32601
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response { id: u64, result: Result<Value, RpcError> },
    Event { ty: String, session_id: String, generation: Option<i64>, payload: Value },
    ServerRequest { id: Value, method: String, params: Value },
    Unknown,
}

pub fn request_frame(id: u64, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

pub fn result_frame(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

pub fn error_frame(id: &Value, code: i64, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

pub fn parse_incoming(text: &str) -> Incoming {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Incoming::Unknown;
    };
    let Some(obj) = v.as_object() else {
        return Incoming::Unknown;
    };
    if let Some(method) = obj.get("method").and_then(Value::as_str) {
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        return match obj.get("id") {
            Some(id) if !id.is_null() => Incoming::ServerRequest { id: id.clone(), method: method.to_string(), params },
            _ if method == "event" => {
                let ty = params.get("type").and_then(Value::as_str).unwrap_or("").to_string();
                if ty.is_empty() {
                    return Incoming::Unknown;
                }
                let payload = params.get("payload").cloned().unwrap_or(Value::Null);
                // The owner's execution stamp rides beside `type`; some frames carry it in the payload.
                let generation =
                    params.get("execution_generation").and_then(Value::as_i64).or_else(|| payload.get("execution_generation").and_then(Value::as_i64));
                Incoming::Event { ty, session_id: params.get("session_id").and_then(Value::as_str).unwrap_or("").to_string(), generation, payload }
            }
            _ => Incoming::Unknown,
        };
    }
    // This client only ever sends integer ids.
    let Some(id) = obj.get("id").and_then(Value::as_u64) else {
        return Incoming::Unknown;
    };
    if let Some(err) = obj.get("error").filter(|e| !e.is_null()) {
        return Incoming::Response {
            id,
            result: Err(RpcError {
                code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                message: err.get("message").and_then(Value::as_str).unwrap_or("request failed").to_string(),
                data: err.get("data").cloned().unwrap_or(Value::Null),
            }),
        };
    }
    Incoming::Response { id, result: Ok(obj.get("result").cloned().unwrap_or(Value::Null)) }
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// One stored conversation, as the sidebar lists it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionRow {
    /// The stored id `session.resume` takes.
    pub id: String,
    pub title: String,
    pub preview: String,
    pub last_active: f64,
    pub message_count: i64,
    pub running: bool,
    pub pinned: bool,
    pub source: String,
    /// The agent (Hermes profile) the conversation belongs to; empty when the server did not say.
    pub profile: String,
}

pub fn parse_session_rows(result: &Value) -> Vec<SessionRow> {
    let Some(rows) = result.get("sessions").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let mut id = text(row, "id");
            if id.is_empty() {
                id = text(row, "session_id");
            }
            if id.is_empty() {
                return None;
            }
            let mut title = text(row, "title");
            if title.trim().is_empty() {
                title = text(row, "root_title");
            }
            let preview = text(row, "preview");
            let last_active = row
                .get("last_active_at")
                .and_then(Value::as_f64)
                .or_else(|| row.get("last_active").and_then(Value::as_f64))
                .or_else(|| row.get("started_at").and_then(Value::as_f64))
                .unwrap_or(0.0);
            Some(SessionRow {
                id,
                title: title.trim().to_string(),
                preview: preview.trim().to_string(),
                last_active,
                message_count: row.get("message_count").and_then(Value::as_i64).unwrap_or(0),
                running: row.get("running").and_then(Value::as_bool).unwrap_or(false),
                pinned: row.get("pinned").and_then(Value::as_bool).unwrap_or(false),
                source: text(row, "source"),
                profile: text(row, "profile"),
            })
        })
        .collect()
}

/// One agent: a Hermes profile with its own conversations, memory and model.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Agent {
    /// The profile's canonical name, which requests carry as `profile`.
    pub name: String,
    /// What people see: the profile's display name, else its name (`default` reads "Hermes").
    pub label: String,
    pub is_default: bool,
    pub has_avatar: bool,
    pub chats: i64,
    /// The profile's Hermes home on the gateway's machine (its memories, SOUL.md, config).
    pub home: String,
}

pub fn agent_label(name: &str, display_name: &str) -> String {
    let display = display_name.trim();
    if !display.is_empty() {
        display.to_string()
    } else if name == "default" || name.is_empty() {
        "Hermes".to_string()
    } else {
        name.to_string()
    }
}

/// The agents of a `profiles.list` result.
pub fn parse_profiles(v: &Value) -> Vec<Agent> {
    v.get("profiles")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|p| {
                    let name = text(p, "name");
                    if name.is_empty() {
                        return None;
                    }
                    Some(Agent {
                        label: agent_label(&name, &text(p, "display_name")),
                        is_default: p.get("is_default").and_then(Value::as_bool).unwrap_or(name == "default"),
                        has_avatar: p.get("has_avatar").and_then(Value::as_bool).unwrap_or(false),
                        chats: 0,
                        home: text(p, "path"),
                        name,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The image bytes of a `data:` URL (`profiles.get_asset`).
pub fn data_url_bytes(url: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let (head, data) = url.strip_prefix("data:")?.split_once(',')?;
    if !head.ends_with(";base64") {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()
}

/// A question the agent is waiting on: run this command? which option?
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Prompt {
    pub clarify: bool,
    pub prompt_id: String,
    pub generation: i64,
    pub title: String,
    pub body: String,
    pub choices: Vec<String>,
    /// Set when the gateway asked through a JSON-RPC request (answered on that id) rather
    /// than through a session event (answered with `approval.respond` / `clarify.respond`).
    pub request_id: Option<Value>,
}

/// A pending prompt from a snapshot's `prompts` list or an `approval.request` /
/// `clarify.request` event payload (same fields).
pub fn parse_prompt(kind: &str, v: &Value, fallback_generation: i64) -> Option<Prompt> {
    let prompt_id = text(v, "prompt_id");
    if prompt_id.is_empty() {
        return None;
    }
    let clarify = kind == "clarify";
    let choices = v.get("choices").and_then(Value::as_array).map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect()).unwrap_or_default();
    Some(Prompt {
        clarify,
        prompt_id,
        generation: v.get("execution_generation").and_then(Value::as_i64).unwrap_or(fallback_generation),
        title: if clarify { text(v, "question") } else { text(v, "description") },
        body: if clarify { String::new() } else { text(v, "command") },
        choices,
        request_id: None,
    })
}

/// The same question asked the older way: a server→client `approval` / `clarify` request.
pub fn parse_request_prompt(id: &Value, method: &str, params: &Value) -> Option<Prompt> {
    match method {
        "approval" => {
            let mut choices: Vec<String> =
                params.get("choices").and_then(Value::as_array).map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect()).unwrap_or_default();
            if choices.is_empty() {
                choices = vec!["once".into(), "session".into(), "deny".into()];
            }
            Some(Prompt {
                clarify: false,
                prompt_id: text(params, "request_id"),
                generation: 0,
                title: text(params, "description"),
                body: text(params, "command"),
                choices,
                request_id: Some(id.clone()),
            })
        }
        "clarify" => {
            // One question at a time: the first of `questions`, or the flat single-question form.
            let q = params.get("questions").and_then(Value::as_array).and_then(|a| a.first()).unwrap_or(params);
            let mut qid = text(q, "qid");
            if qid.is_empty() {
                qid = text(params, "request_id");
            }
            Some(Prompt {
                clarify: true,
                prompt_id: qid,
                generation: 0,
                title: text(q, "question"),
                body: String::new(),
                choices: q
                    .get("choices")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect())
                    .unwrap_or_default(),
                request_id: Some(id.clone()),
            })
        }
        _ => None,
    }
}

/// What `session.create` / `session.resume` answer with, reduced to what this client reads.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// The live id prompts and events use.
    pub session_id: String,
    /// The stored id the sidebar lists.
    pub stored_id: String,
    pub subscription_id: String,
    pub rows: Vec<Value>,
    pub running: bool,
    pub generation: i64,
    pub revision: i64,
    pub model: String,
    pub provider: String,
    pub title: String,
    pub cwd: String,
    pub profile: String,
    /// The reasoning level the session runs with (empty: the model's default).
    pub reasoning: String,
    pub prompts: Vec<Prompt>,
    /// Text of the turn in flight that history does not hold yet (older gateways' `inflight`).
    pub inflight_user: String,
    pub inflight_assistant: String,
    /// The agent's task list (`todo_state`), with its revision.
    pub todos: Option<(i64, Vec<Todo>)>,
    /// Prompts waiting behind the running turn.
    pub queued: Vec<Queued>,
    pub usage: Option<Usage>,
    pub fast: bool,
}

pub fn parse_snapshot(v: &Value) -> Snapshot {
    let info = v.get("info").cloned().unwrap_or(Value::Null);
    let rows = v.get("display_messages").and_then(Value::as_array).or_else(|| v.get("messages").and_then(Value::as_array)).cloned().unwrap_or_default();
    let generation = v.get("execution_generation").and_then(Value::as_i64).or_else(|| info.get("execution_generation").and_then(Value::as_i64)).unwrap_or(0);
    let prompts = v
        .get("prompts")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|p| parse_prompt(p.get("kind").and_then(Value::as_str).unwrap_or("approval"), p, generation)).collect())
        .unwrap_or_default();
    let session_id = text(v, "session_id");
    let mut stored_id = text(v, "stored_session_id");
    if stored_id.is_empty() {
        stored_id = text(&info, "stored_session_id");
    }
    if stored_id.is_empty() {
        stored_id = session_id.clone();
    }
    let inflight = v.get("inflight").cloned().unwrap_or(Value::Null);
    Snapshot {
        session_id,
        stored_id,
        subscription_id: text(v, "subscription_id"),
        rows,
        running: v.get("running").and_then(Value::as_bool).or_else(|| info.get("running").and_then(Value::as_bool)).unwrap_or(false),
        generation,
        revision: v.get("revision").and_then(Value::as_i64).unwrap_or(0),
        model: text(&info, "model"),
        provider: text(&info, "provider"),
        title: text(&info, "title"),
        cwd: text(&info, "cwd"),
        profile: text(&info, "profile_name"),
        reasoning: text(&info, "reasoning_effort"),
        prompts,
        inflight_user: text(&inflight, "user"),
        inflight_assistant: text(&inflight, "assistant"),
        todos: v.get("todo_state").and_then(parse_todos),
        queued: parse_pending(v),
        usage: info.get("usage").and_then(parse_usage),
        fast: info.get("fast").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// One entry of the agent's task list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Todo {
    pub id: String,
    pub content: String,
    /// `pending`, `in_progress`, `completed` or `cancelled`.
    pub status: String,
    /// How deep under other entries (`parent`) it sits.
    pub depth: usize,
}

/// A `{todos, revision}` snapshot (`todo.updated`, a snapshot's `todo_state`, a todo tool's result).
pub fn parse_todos(v: &Value) -> Option<(i64, Vec<Todo>)> {
    let list = v.get("todos")?.as_array()?;
    let revision = v.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let parents: std::collections::HashMap<String, String> =
        list.iter().filter_map(|t| Some((text(t, "id"), t.get("parent").and_then(Value::as_str)?.to_string()))).collect();
    let todos = list
        .iter()
        .filter_map(|t| {
            let content = text(t, "content");
            if content.trim().is_empty() {
                return None;
            }
            let id = text(t, "id");
            let mut depth = 0;
            let mut at = id.clone();
            while let Some(parent) = parents.get(&at) {
                depth += 1;
                if depth > 4 || parent == &id {
                    break;
                }
                at = parent.clone();
            }
            let status = match text(t, "status").as_str() {
                s @ ("pending" | "in_progress" | "completed" | "cancelled") => s.to_string(),
                _ => "pending".to_string(),
            };
            Some(Todo { id, content: content.trim().to_string(), status, depth })
        })
        .collect();
    Some((revision, todos))
}

/// A prompt the gateway holds behind the running turn.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Queued {
    pub admission_id: String,
    pub text: String,
    /// Handed to the running turn as a steer, not yet consumed.
    pub steering: bool,
}

/// The visible queued admissions of a snapshot (`pending`).
pub fn parse_pending(v: &Value) -> Vec<Queued> {
    v.get("pending")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|p| text(p, "status") == "queued" || p.get("steering").and_then(Value::as_bool) == Some(true))
                .filter(|p| text(p, "display_kind") != "hidden" && p.get("automation").and_then(Value::as_bool) != Some(true))
                .map(|p| Queued {
                    admission_id: text(p, "admission_id"),
                    text: text(p, "text"),
                    steering: p.get("steering").and_then(Value::as_bool).unwrap_or(false),
                })
                .filter(|q| !q.admission_id.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// What the conversation has used: its context window and its tokens.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Usage {
    pub context_used: i64,
    pub context_max: i64,
    /// 0–100.
    pub context_percent: f64,
    pub input: i64,
    pub output: i64,
    pub total: i64,
    pub calls: i64,
    pub compressions: i64,
    pub cost_usd: Option<f64>,
}

/// A `Usage` object (`session.usage`'s `usage`, a snapshot's `info.usage`), or the older flat
/// counters a `session.usage` frame also carries.
pub fn parse_usage(v: &Value) -> Option<Usage> {
    if !v.is_object() {
        return None;
    }
    let int = |keys: &[&str]| keys.iter().find_map(|k| v.get(*k).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))).unwrap_or(0);
    let context_used = int(&["context_used", "context_tokens"]);
    let context_max = int(&["context_max", "context_length", "config_context_length"]);
    let context_percent =
        v.get("context_percent").and_then(Value::as_f64).unwrap_or_else(
            || {
                if context_max > 0 {
                    context_used as f64 * 100.0 / context_max as f64
                } else {
                    0.0
                }
            },
        );
    let usage = Usage {
        context_used,
        context_max,
        context_percent: context_percent.clamp(0.0, 100.0),
        input: int(&["input", "input_tokens"]),
        output: int(&["output", "output_tokens"]),
        total: int(&["total", "total_tokens"]),
        calls: int(&["calls", "api_calls"]),
        compressions: int(&["compressions", "compression_count"]),
        cost_usd: v.get("cost_usd").and_then(Value::as_f64),
    };
    (usage.context_max > 0 || usage.total > 0 || usage.context_used > 0).then_some(usage)
}

/// Token counts as the status bar writes them: `950`, `12.4k`, `1.2M`.
pub fn token_count(n: i64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1_000_000.0),
        n if n >= 10_000 => format!("{}k", (n as f64 / 1000.0).round() as i64),
        n if n >= 1000 => format!("{:.1}k", n as f64 / 1000.0),
        n => n.to_string(),
    }
}

/// One provider and the models it offers, for the model picker.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderModels {
    pub slug: String,
    pub name: String,
    pub current: bool,
    pub models: Vec<String>,
    /// Reasoning levels a model declares (`capabilities[model].reasoning_efforts`); absent: unknown.
    pub efforts: std::collections::HashMap<String, Vec<String>>,
    /// What each model can do, as the webapp's reasoning menu reads it.
    pub caps: std::collections::HashMap<String, ModelCaps>,
}

/// One model's reasoning controls (`capabilities[model]`).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCaps {
    /// It takes an effort level at all.
    pub reasoning: bool,
    /// Thinking can be switched off (`none`).
    pub can_disable: bool,
    /// It has a fast mode.
    pub fast: bool,
    /// The levels it declares; empty: every level.
    pub efforts: Vec<String>,
}

impl Default for ModelCaps {
    fn default() -> Self {
        ModelCaps { reasoning: true, can_disable: true, fast: false, efforts: Vec::new() }
    }
}

/// `(providers, current model, current provider)` from a `model.options` result. Providers
/// without credentials are left out: picking one of their models could only fail.
pub fn parse_model_options(v: &Value) -> (Vec<ProviderModels>, String, String) {
    let providers = v
        .get("providers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|p| p.get("authenticated").and_then(Value::as_bool).unwrap_or(true))
                .filter_map(|p| {
                    let models: Vec<String> = p
                        .get("models")
                        .and_then(Value::as_array)
                        .map(|m| m.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    if models.is_empty() {
                        return None;
                    }
                    let slug = text(p, "slug");
                    let mut name = text(p, "name");
                    if name.is_empty() {
                        name = slug.clone();
                    }
                    let efforts = p
                        .get("capabilities")
                        .and_then(Value::as_object)
                        .map(|caps| {
                            caps.iter()
                                .filter_map(|(model, c)| {
                                    let levels: Vec<String> =
                                        c.get("reasoning_efforts")?.as_array()?.iter().filter_map(|l| l.as_str().map(str::to_string)).collect();
                                    Some((model.clone(), levels))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let caps = p
                        .get("capabilities")
                        .and_then(Value::as_object)
                        .map(|caps| {
                            caps.iter()
                                .map(|(model, c)| {
                                    let flag = |k: &str, d: bool| c.get(k).and_then(Value::as_bool).unwrap_or(d);
                                    let levels: Vec<String> = c
                                        .get("reasoning_efforts")
                                        .and_then(Value::as_array)
                                        .map(|a| a.iter().filter_map(|l| l.as_str().map(str::to_string)).collect())
                                        .unwrap_or_default();
                                    (
                                        model.clone(),
                                        ModelCaps {
                                            reasoning: flag("reasoning", true),
                                            can_disable: flag("can_disable_reasoning", true),
                                            fast: flag("fast", false),
                                            efforts: levels,
                                        },
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(ProviderModels { slug, name, current: p.get("is_current").and_then(Value::as_bool).unwrap_or(false), models, efforts, caps })
                })
                .collect()
        })
        .unwrap_or_default();
    (providers, text(v, "model"), text(v, "provider"))
}

/// One `complete.slash` suggestion.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Completion {
    /// What replaces the typed token.
    pub text: String,
    pub display: String,
    pub meta: String,
}

/// `(suggestions, where in the typed text they replace from)`.
pub fn parse_completions(v: &Value) -> (Vec<Completion>, usize) {
    let items = v
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|i| {
                    let t = text(i, "text");
                    if t.is_empty() {
                        return None;
                    }
                    let mut display = text(i, "display");
                    if display.is_empty() {
                        display = t.clone();
                    }
                    Some(Completion { text: t, display, meta: text(i, "meta") })
                })
                .collect()
        })
        .unwrap_or_default();
    let from = v.get("replace_from").and_then(Value::as_u64).unwrap_or(0) as usize;
    (items, from)
}

/// How the composer names a reasoning level.
pub fn effort_label(effort: &str) -> String {
    match effort {
        "" => "Auto".into(),
        "none" | "false" | "disabled" => "Off".into(),
        "minimal" => "Minimal".into(),
        "low" => "Low".into(),
        "medium" => "Med".into(),
        "high" => "High".into(),
        "xhigh" => "XHigh".into(),
        "max" => "Max".into(),
        "ultra" => "Ultra".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

/// A model id as the composer shows it: the part after the vendor prefix.
pub fn model_label(model: &str) -> String {
    let short = model.rsplit('/').next().unwrap_or(model);
    short.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let frame = request_frame(7, "session.list", json!({"scope": "stored"}));
        let v: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], 7);
        assert_eq!(v["method"], "session.list");
        assert_eq!(v["params"]["scope"], "stored");
    }

    #[test]
    fn parses_responses() {
        assert_eq!(parse_incoming(r#"{"jsonrpc":"2.0","id":3,"result":{"pong":true}}"#), Incoming::Response { id: 3, result: Ok(json!({"pong": true})) });
        match parse_incoming(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32601,"message":"nope"}}"#) {
            Incoming::Response { id: 4, result: Err(e) } => {
                assert!(e.method_not_found());
                assert_eq!(e.message, "nope");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(parse_incoming("not json"), Incoming::Unknown);
        assert_eq!(parse_incoming("[1,2]"), Incoming::Unknown);
    }

    #[test]
    fn parses_events_with_their_generation() {
        let frame = r#"{"jsonrpc":"2.0","method":"event","params":{"type":"message.delta","session_id":"s1","seq":4,"execution_generation":3,"payload":{"text":"hi"}}}"#;
        assert_eq!(
            parse_incoming(frame),
            Incoming::Event { ty: "message.delta".into(), session_id: "s1".into(), generation: Some(3), payload: json!({"text": "hi"}) }
        );
        let ready = r#"{"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{"replay_epoch":"e","change_events":true,"skin":{}}}}"#;
        match parse_incoming(ready) {
            Incoming::Event { ty, session_id, generation, .. } => {
                assert_eq!(ty, "gateway.ready");
                assert_eq!(session_id, "");
                assert_eq!(generation, None);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn parses_server_requests() {
        let frame = r#"{"jsonrpc":"2.0","id":"srq-7","method":"approval","params":{"session_id":"s","request_id":"r1","command":"rm -rf build","description":"Delete build output"}}"#;
        let Incoming::ServerRequest { id, method, params } = parse_incoming(frame) else {
            panic!("not a server request");
        };
        assert_eq!(id, json!("srq-7"));
        let prompt = parse_request_prompt(&id, &method, &params).unwrap();
        assert!(!prompt.clarify);
        assert_eq!(prompt.body, "rm -rf build");
        assert_eq!(prompt.choices, vec!["once", "session", "deny"]);
        assert_eq!(prompt.request_id, Some(json!("srq-7")));
        let answer: Value = serde_json::from_str(&result_frame(&id, json!({"choice": "once"}))).unwrap();
        assert_eq!(answer, json!({"jsonrpc": "2.0", "id": "srq-7", "result": {"choice": "once"}}));
        let refusal: Value = serde_json::from_str(&error_frame(&id, -32601, "not supported")).unwrap();
        assert_eq!(refusal["error"]["code"], -32601);
    }

    #[test]
    fn session_rows() {
        let rows = parse_session_rows(&json!({"scope": "stored", "sessions": [
            {"session_id": "live-1", "id": "20261201_a", "title": " Q4 plan ", "source": "gui", "started_at": 10.0, "message_count": 4, "running": true, "last_active_at": 99.5, "pinned": true, "preview": "Outline"},
            {"session_id": "20261130_b", "id": "20261130_b", "title": "", "root_title": "Parent", "source": null, "started_at": 5.0, "message_count": 0, "running": false},
            {"title": "no id"}
        ]}));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "20261201_a");
        assert_eq!(rows[0].title, "Q4 plan");
        assert!(rows[0].running && rows[0].pinned);
        assert_eq!(rows[0].last_active, 99.5);
        assert_eq!(rows[1].title, "Parent");
        assert_eq!(rows[1].last_active, 5.0);
    }

    #[test]
    fn agents_and_cross_profile_rows() {
        let agents = parse_profiles(&json!({"profiles": [
            {"name": "default", "path": "/h/.hermes", "is_default": true},
            {"name": "echo", "path": "/h/.hermes/profiles/echo", "display_name": " Echo ", "has_avatar": true}
        ]}));
        assert_eq!(agents.len(), 2);
        assert_eq!((agents[0].label.as_str(), agents[0].is_default), ("Hermes", true));
        assert_eq!((agents[1].label.as_str(), agents[1].has_avatar), ("Echo", true));
        // `/api/profiles/sessions` rows: `last_active`, tagged with their profile.
        let rows =
            parse_session_rows(&json!({"sessions": [{"id": "s1", "title": "重啟 cli proxy", "last_active": 50.0, "started_at": 1.0, "profile": "echo"}]}));
        assert_eq!((rows[0].profile.as_str(), rows[0].last_active), ("echo", 50.0));
        assert_eq!(data_url_bytes("data:image/png;base64,aGk="), Some(b"hi".to_vec()));
        assert_eq!(data_url_bytes("https://x/y.png"), None);
    }

    #[test]
    fn snapshot_prefers_the_display_projection() {
        let snap = parse_snapshot(&json!({
            "session_id": "live", "stored_session_id": "stored", "subscription_id": "sub",
            "messages": [{"role": "user", "content": "raw"}],
            "display_messages": [{"role": "user", "text": "shown"}, {"role": "assistant", "text": "reply"}],
            "running": true, "execution_generation": 5, "revision": 12, "authority_epoch": 1,
            "prompts": [{"kind": "approval", "prompt_id": "p1", "execution_generation": 5, "choices": ["once", "deny"], "command": "ls", "description": "List"}],
            "info": {"model": "anthropic/claude-sonnet-4.5", "provider": "openrouter", "cwd": "/home/me/m1", "profile_name": "default"}
        }));
        assert_eq!(snap.session_id, "live");
        assert_eq!(snap.stored_id, "stored");
        assert_eq!(snap.rows.len(), 2);
        assert_eq!(snap.rows[0]["text"], "shown");
        assert!(snap.running);
        assert_eq!((snap.generation, snap.revision), (5, 12));
        assert_eq!(snap.prompts.len(), 1);
        assert_eq!(snap.prompts[0].title, "List");
        assert_eq!(model_label(&snap.model), "claude-sonnet-4.5");
    }

    #[test]
    fn completions_and_efforts() {
        let (items, from) = parse_completions(
            &json!({"items": [{"text": "/compress", "display": "/compress", "meta": "Shrink the context"}, {"text": ""}], "replace_from": 0}),
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].meta, "Shrink the context");
        assert_eq!(from, 0);
        assert_eq!(effort_label("medium"), "Med");
        assert_eq!(effort_label("turbo"), "Turbo");
        let (providers, _, _) = parse_model_options(
            &json!({"providers": [{"slug": "a", "name": "A", "models": ["m"], "capabilities": {"m": {"reasoning_efforts": ["low", "high"]}}}]}),
        );
        assert_eq!(providers[0].efforts["m"], vec!["low", "high"]);
    }

    #[test]
    fn model_options_skip_unusable_providers() {
        let (providers, model, provider) = parse_model_options(&json!({
            "model": "gpt-5.5", "provider": "openai",
            "providers": [
                {"slug": "openai", "name": "OpenAI", "models": ["gpt-5.5", "gpt-5.5-mini"], "is_current": true, "authenticated": true},
                {"slug": "xai", "name": "xAI", "models": ["grok"], "authenticated": false},
                {"slug": "empty", "name": "Empty", "models": []}
            ]
        }));
        assert_eq!((model.as_str(), provider.as_str()), ("gpt-5.5", "openai"));
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].models.len(), 2);
        assert!(providers[0].current);
    }

    #[test]
    fn todos_nest_under_their_parents() {
        let v = json!({"revision": 3, "todos": [
            {"id": "a", "content": "Plan", "status": "completed"},
            {"id": "b", "content": "Build", "status": "in_progress"},
            {"id": "c", "content": "Tests", "status": "pending", "parent": "b"},
            {"id": "d", "content": "  ", "status": "pending"},
            {"id": "e", "content": "Odd", "status": "weird"}
        ]});
        let (revision, todos) = parse_todos(&v).unwrap();
        assert_eq!(revision, 3);
        assert_eq!(todos.len(), 4);
        assert_eq!(todos[2].depth, 1);
        assert_eq!(todos[3].status, "pending");
    }

    #[test]
    fn queued_admissions_and_usage_come_from_a_snapshot() {
        let v = json!({
            "session_id": "live", "pending": [
                {"admission_id": "a1", "status": "queued", "text": "next"},
                {"admission_id": "a2", "status": "started", "text": "now"},
                {"admission_id": "a3", "status": "queued", "text": "auto", "automation": true}
            ],
            "info": {"usage": {"context_used": 50000, "context_max": 200000, "total": 61234, "cost_usd": 0.12}}
        });
        let snap = parse_snapshot(&v);
        assert_eq!(snap.queued, vec![Queued { admission_id: "a1".into(), text: "next".into(), steering: false }]);
        let usage = snap.usage.unwrap();
        assert_eq!(usage.context_percent, 25.0);
        assert_eq!(token_count(usage.total), "61k");
        assert_eq!(token_count(1234), "1.2k");
        assert!(parse_usage(&json!({})).is_none());
        let flat = parse_usage(&json!({"context_tokens": 10, "context_length": 100, "total_tokens": 5})).unwrap();
        assert_eq!(flat.context_percent, 10.0);
    }
}
