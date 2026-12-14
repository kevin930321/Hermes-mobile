//! The engine end to end against a stand-in gateway socket that speaks `hermes-gateway-v1`
//! frames: handshake, listing, a new chat that streams, resuming with an approval, redialling.

use futures_util::{SinkExt, StreamExt};
use hermes_core::{Command, Engine, ItemKind, Phase, Update};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

fn event(ty: &str, session: Option<&str>, generation: Option<i64>, payload: Value) -> Message {
    let mut params = json!({"type": ty, "payload": payload});
    if let Some(session) = session {
        params["session_id"] = json!(session);
    }
    if let Some(generation) = generation {
        params["execution_generation"] = json!(generation);
    }
    Message::Text(json!({"jsonrpc": "2.0", "method": "event", "params": params}).to_string().into())
}

fn snapshot(live: &str, stored: &str, rows: Value) -> Value {
    json!({
        "session_id": live, "stored_session_id": stored, "messages": [], "display_messages": rows, "message_count": 0,
        "running": false, "authority_epoch": 1, "replay_epoch": "e1", "last_sequence": 0, "subscription_id": format!("sub-{live}"),
        "revision": 3, "execution_generation": 4, "pending": [], "prompts": [],
        "info": {"desktop_protocol": "hermes-gateway-v1", "model": "test-model", "cwd": "/srv/work/m1"}
    })
}

/// Serve gateway sockets one after another. Every request is reported on `seen`; `drop_now`
/// closes the current socket (the next dial is accepted again).
async fn gateway(listener: TcpListener, seen: UnboundedSender<Value>, drop_now: Arc<Notify>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { return };
        // A plain HTTP request (the cross-profile REST list) fails the upgrade and is dropped,
        // which sends the client to the socket's own list.
        tokio::spawn(serve(stream, seen.clone(), drop_now.clone()));
    }
}

async fn serve(stream: tokio::net::TcpStream, seen: UnboundedSender<Value>, drop_now: Arc<Notify>) {
    {
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { return };
        let ready = event("gateway.ready", None, None, json!({"skin": {}, "change_events": true, "replay_epoch": "e1", "session_authority": true}));
        if ws.send(ready).await.is_err() {
            return;
        }
        loop {
            let message = tokio::select! {
                message = ws.next() => message,
                _ = drop_now.notified() => {
                    let _ = ws.close(None).await;
                    break;
                }
            };
            let Some(Ok(message)) = message else { break };
            let Message::Text(text) = message else { continue };
            let request: Value = serde_json::from_str(&text.to_string()).unwrap_or(Value::Null);
            let _ = seen.send(request.clone());
            let id = request["id"].clone();
            let params = request["params"].clone();
            let result = match request["method"].as_str().unwrap_or("") {
                "client.capabilities" | "client.hello" => Ok(json!({"server_requests": ["approval", "clarify"]})),
                "runtime.describe" => Ok(json!({
                    "instance_id": "i1", "profile_id": "default", "authority_epoch": 1, "capabilities": [],
                    "session_create": {"sources": ["tui", "gui"], "parameters": ["request_id", "source", "client", "model", "provider"]}
                })),
                "profiles.list" => Ok(json!({"profiles": [
                    {"name": "default", "path": "/h/.hermes", "is_default": true},
                    {"name": "echo", "path": "/h/.hermes/profiles/echo", "display_name": "Echo"}
                ]})),
                "session.list" => Ok(if params["profile"] == "echo" {
                    json!({"scope": "stored", "sessions": [
                        {"session_id": "echo-1", "id": "echo-1", "title": "重啟 cli proxy", "source": "gui", "started_at": 3.0, "message_count": 2, "running": false}
                    ]})
                } else {
                    json!({"scope": "stored", "sessions": [
                        {"session_id": "old-1", "id": "old-1", "title": "Earlier chat", "source": "gui", "started_at": 1.0, "message_count": 2, "running": false}
                    ]})
                }),
                "model.options" => Ok(
                    json!({"model": "test-model", "provider": "mock", "providers": [{"slug": "mock", "name": "Mock", "models": ["test-model"], "is_current": true}]}),
                ),
                "ping" => Ok(json!({"pong": true})),
                "session.create" => Ok(snapshot("live-new", "stored-new", json!([]))),
                "session.resume" if params["session_id"] == "busy-1" => {
                    let mut snap = snapshot("live-busy", "busy-1", json!([{"role": "user", "text": "Build it", "row_id": 7}]));
                    snap["running"] = json!(true);
                    snap["pending"] = json!([
                        {"admission_id": "a-old", "status": "queued", "text": "and then docs", "sequence": 2, "input_id": "i"},
                        {"admission_id": "a-now", "status": "started", "text": "Build it", "sequence": 1, "input_id": "j"}
                    ]);
                    snap["todo_state"] = json!({"revision": 1, "todos": [{"id": "1", "content": "Plan", "status": "completed"}]});
                    snap["info"]["usage"] = json!({"context_used": 30000, "context_max": 120000, "total": 42000});
                    Ok(snap)
                }
                "session.resume" => Ok(snapshot(
                    "live-old",
                    "old-1",
                    json!([
                        {"role": "user", "text": "What is in this folder?", "row_id": 41},
                        {"role": "assistant", "text": "Two files."}
                    ]),
                )),
                "session.detach" => Ok(json!({"detached": true})),
                "image.attach_bytes" => Ok(json!({"attached": true, "path": "/srv/uploads/photo.jpg", "mime": "image/jpeg", "name": params["filename"]})),
                "file.attach" => Ok(
                    json!({"attached": true, "name": params["name"], "path": "/srv/uploads/notes.md", "ref_path": "uploads/notes.md", "ref_text": "@file:uploads/notes.md", "uploaded": true}),
                ),
                "slash.exec" => Ok(json!({"type": "exec", "output": format!("ran {}", params["command"].as_str().unwrap_or(""))})),
                "complete.slash" => Ok(json!({"items": [{"text": "/compress", "display": "/compress", "meta": "Shrink the context"}], "replace_from": 0})),
                "session.mutate" => {
                    Ok(json!({"session_id": params["session_id"], "operation": params["operation"], "revision": 9, "effort": params["payload"]["effort"]}))
                }
                "approval.respond" => Ok(json!({"status": "resolved", "prompt_id": params["prompt_id"]})),
                "prompt.submit" if params["session_id"] == "live-busy" => Ok(
                    json!({"admission_id": "a-new", "ref": {"profile_id": "default", "session_id": "live-busy"}, "sequence": 3, "status": "queued", "outcome": null, "authority_epoch": 1, "execution_generation": 4}),
                ),
                "prompt.steer_queued" | "prompt.cancel" => Ok(
                    json!({"admission_id": params["admission_id"], "ref": {"profile_id": "default", "session_id": "live-busy"}, "sequence": 3, "status": "started", "outcome": null, "authority_epoch": 1, "execution_generation": 4}),
                ),
                "prompt.btw" => Ok(json!({"task_id": "t1"})),
                "prompt.submit" => Ok(
                    json!({"admission_id": "a1", "ref": {"profile_id": "default", "session_id": params["session_id"]}, "sequence": 1, "status": "started", "outcome": null, "authority_epoch": 1, "execution_generation": 5}),
                ),
                _ => Err(json!({"code": -32601, "message": "method not found"})),
            };
            let frame = match result {
                Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
            };
            if ws.send(Message::Text(frame.to_string().into())).await.is_err() {
                break;
            }
            // What the gateway does on its own after answering.
            let session = params["session_id"].as_str().map(str::to_string);
            let follow_ups: Vec<Message> = match request["method"].as_str().unwrap_or("") {
                "prompt.submit" if session.as_deref() == Some("live-busy") => Vec::new(),
                "prompt.btw" => {
                    vec![event("btw.complete", session.as_deref(), None, json!({"task_id": "t1", "text": "Port 9120.", "question": "which port?"}))]
                }
                "session.resume" if session.as_deref() == Some("busy-1") => vec![
                    event(
                        "todo.updated",
                        Some("live-busy"),
                        Some(4),
                        json!({"revision": 2, "todos": [
                            {"id": "1", "content": "Plan", "status": "completed"},
                            {"id": "2", "content": "Write code", "status": "in_progress"}
                        ]}),
                    ),
                    event("todo.updated", Some("live-busy"), Some(4), json!({"revision": 1, "todos": []})),
                    event("session.usage", Some("live-busy"), Some(4), json!({"usage": {"context_used": 60000, "context_max": 120000, "total": 80000}})),
                    event(
                        "subagent.start",
                        Some("live-busy"),
                        Some(4),
                        json!({"goal": "Read the docs", "task_count": 1, "task_index": 0, "subagent_id": "s1"}),
                    ),
                ],
                "prompt.submit" => vec![
                    event("message.start", session.as_deref(), Some(5), json!({})),
                    event("message.delta", session.as_deref(), Some(5), json!({"text": "Hello"})),
                    event("message.delta", session.as_deref(), Some(5), json!({"text": " world"})),
                    event("message.complete", session.as_deref(), Some(5), json!({"text": "Hello world", "status": "complete"})),
                    event("session.title", session.as_deref(), None, json!({"session_id": "stored-new", "title": "Greeting"})),
                    // An event for some other conversation must not leak into this one.
                    event("message.delta", Some("someone-else"), Some(1), json!({"text": "LEAK"})),
                ],
                "session.resume" => vec![event(
                    "approval.request",
                    Some("live-old"),
                    Some(6),
                    json!({"kind": "approval", "prompt_id": "p1", "execution_generation": 6, "command": "ls", "description": "List files", "choices": ["once", "deny"]}),
                )],
                _ => Vec::new(),
            };
            for message in follow_ups {
                if ws.send(message).await.is_err() {
                    break;
                }
            }
        }
    }
}

struct Harness {
    engine: Engine,
    updates: UnboundedReceiver<Update>,
    backlog: Vec<Update>,
    seen: UnboundedReceiver<Value>,
    drop_now: Arc<Notify>,
    dir: PathBuf,
}

impl Harness {
    async fn start() -> Harness {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("hermes-engine-test-{}", hermes_core::util::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // Already signed in to a gateway whose gate is off.
        std::fs::write(dir.join("hermes-mobile.json"), json!({"connection": {"url": format!("http://127.0.0.1:{port}"), "mode": "none"}}).to_string()).unwrap();
        let (seen_tx, seen) = unbounded_channel();
        let drop_now = Arc::new(Notify::new());
        tokio::spawn(gateway(listener, seen_tx, drop_now.clone()));
        let (update_tx, updates) = unbounded_channel();
        let engine = Engine::start_on_current_runtime(Some(dir.clone()), move |update| {
            let _ = update_tx.send(update);
        });
        Harness { engine, updates, backlog: Vec::new(), seen, drop_now, dir }
    }

    /// The first update that `accept`s, among those already received and those still to come.
    /// Updates it passes over stay available to later calls, so a test does not depend on the
    /// order in which unrelated updates happen to arrive.
    async fn update(&mut self, what: &str, accept: impl Fn(&Update) -> bool) -> Update {
        if let Some(pos) = self.backlog.iter().position(&accept) {
            return self.backlog.remove(pos);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let update = tokio::time::timeout_at(deadline, self.updates.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                .expect("the engine is running");
            if accept(&update) {
                return update;
            }
            self.backlog.push(update);
        }
    }

    async fn request(&mut self, method: &str) -> Value {
        let wait = async {
            loop {
                let request = self.seen.recv().await.expect("the gateway is running");
                if request["method"] == method {
                    return request;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(15), wait).await.unwrap_or_else(|_| panic!("timed out waiting for the {method} request"))
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_chat_is_created_on_first_send_and_streams() {
    let mut h = Harness::start().await;
    h.update("the conversation list", |u| matches!(u, Update::Sessions(rows) if rows.len() == 1 && rows[0].title == "Earlier chat")).await;
    h.update("the model list", |u| matches!(u, Update::Models { model, .. } if model == "test-model")).await;
    let models = h.request("model.options").await;
    assert_eq!(models["params"]["explicit_only"], true);
    assert_eq!(models["params"]["profile"], "default");

    h.engine.send(Command::Send("Say hello".into()));
    let create = h.request("session.create").await;
    assert_eq!(create["params"]["source"], "gui");
    assert_eq!(create["params"]["client"]["name"], "hermes-mobile");
    assert_eq!(create["params"]["profile"], "default");
    assert!(create["params"]["request_id"].as_str().unwrap().len() >= 32);
    let submit = h.request("prompt.submit").await;
    assert_eq!(submit["params"]["session_id"], "live-new");
    assert_eq!(submit["params"]["text"], "Say hello");
    assert!(submit["params"]["input_id"].is_string());

    let done = h.update("the finished reply", |u| matches!(u, Update::ItemUpdated(1, item) if item.text == "Hello world" && !item.streaming)).await;
    let Update::ItemUpdated(_, item) = done else { unreachable!() };
    assert_eq!(item.kind, ItemKind::Assistant);
    assert!(!item.text.contains("LEAK"));
    let view = h.update("the idle, titled conversation", |u| matches!(u, Update::Session(view) if !view.running && view.title == "Greeting")).await;
    let Update::Session(view) = view else { unreachable!() };
    assert_eq!(view.id, "stored-new");
    assert_eq!(view.model, "test-model");
    assert_eq!(view.workspace, "m1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resuming_shows_history_and_answers_an_approval() {
    let mut h = Harness::start().await;
    h.update("the conversation list", |u| matches!(u, Update::Sessions(rows) if rows.len() == 1)).await;

    h.engine.send(Command::OpenSession("old-1".into()));
    let resume = h.request("session.resume").await;
    assert_eq!(resume["params"]["session_id"], "old-1");
    assert_eq!(resume["params"]["display_projection"], true);
    let items = h.update("the stored history", |u| matches!(u, Update::Items(items) if items.len() == 2)).await;
    let Update::Items(items) = items else { unreachable!() };
    assert_eq!(items[0].kind, ItemKind::User);
    assert_eq!(items[1].text, "Two files.");

    let prompt = h.update("the approval", |u| matches!(u, Update::Prompt(Some(_)))).await;
    let Update::Prompt(Some(prompt)) = prompt else { unreachable!() };
    assert_eq!(prompt.body, "ls");
    assert_eq!(prompt.choices, vec!["once", "deny"]);

    h.engine.send(Command::Approve { choice: "once".into() });
    let answer = h.request("approval.respond").await;
    assert_eq!(answer["params"], json!({"session_id": "live-old", "execution_generation": 6, "prompt_id": "p1", "choice": "once", "profile": "default"}));

    // Starting a new chat lets go of the open one.
    h.engine.send(Command::NewSession);
    let detach = h.request("session.detach").await;
    assert_eq!(detach["params"], json!({"session_id": "live-old", "subscription_id": "sub-live-old"}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_socket_is_redialled_and_the_open_chat_resumed() {
    let mut h = Harness::start().await;
    h.update("going online", |u| matches!(u, Update::Phase(Phase::Online))).await;
    h.engine.send(Command::OpenSession("old-1".into()));
    h.update("the stored history", |u| matches!(u, Update::Items(items) if items.len() == 2)).await;

    h.drop_now.notify_one();
    h.update("noticing the drop", |u| matches!(u, Update::Phase(Phase::Reconnecting))).await;
    h.update("coming back", |u| matches!(u, Update::Phase(Phase::Online))).await;
    // The open conversation is re-read from the gateway rather than trusted from memory.
    h.update("the re-read history", |u| matches!(u, Update::Items(items) if items.len() == 2)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_agent_lists_its_chats_and_starts_chats_there() {
    let mut h = Harness::start().await;
    let agents = h.update("the agents", |u| matches!(u, Update::Agents { agents, .. } if agents.len() == 2)).await;
    let Update::Agents { agents, selected } = agents else { unreachable!() };
    assert_eq!(selected, "default");
    assert_eq!(agents[1].label, "Echo");
    h.update("the default agent's chats", |u| matches!(u, Update::Sessions(rows) if rows.len() == 1 && rows[0].title == "Earlier chat")).await;

    h.engine.send(Command::SelectAgent("echo".into()));
    h.update("Echo picked", |u| matches!(u, Update::Agents { selected, .. } if selected == "echo")).await;
    let models = loop {
        let m = h.request("model.options").await;
        if m["params"]["profile"] == "echo" {
            break m;
        }
    };
    assert_eq!(models["params"]["explicit_only"], true);

    h.engine.send(Command::RefreshSessions);
    let list = loop {
        let l = h.request("session.list").await;
        if l["params"]["profile"] == "echo" {
            break l;
        }
    };
    assert_eq!(list["params"]["scope"], "stored");
    h.update("Echo's chats", |u| matches!(u, Update::Sessions(rows) if rows.len() == 1 && rows[0].title == "重啟 cli proxy")).await;

    h.engine.send(Command::Send("hi Echo".into()));
    let create = h.request("session.create").await;
    assert_eq!(create["params"]["profile"], "echo");
    let submit = h.request("prompt.submit").await;
    assert_eq!(submit["params"]["profile"], "echo");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn images_are_uploaded_then_submitted_with_the_prompt() {
    let mut h = Harness::start().await;
    h.update("going online", |u| matches!(u, Update::Phase(Phase::Online))).await;
    h.engine.send(Command::SendWithImages {
        text: "What is this?".into(),
        images: vec![hermes_core::engine::Upload { name: "photo.jpg".into(), bytes: vec![1, 2, 3] }],
        files: vec![hermes_core::engine::Upload { name: "notes.md".into(), bytes: b"# hi".to_vec() }],
    });
    h.request("session.create").await;
    let attach = h.request("image.attach_bytes").await;
    assert_eq!(attach["params"]["content_base64"], "AQID");
    assert_eq!(attach["params"]["filename"], "photo.jpg");
    let file = h.request("file.attach").await;
    assert_eq!(file["params"]["name"], "notes.md");
    assert_eq!(file["params"]["data_url"], "data:text/markdown;base64,IyBoaQ==");
    let submit = h.request("prompt.submit").await;
    assert_eq!(submit["params"]["text"], "@file:uploads/notes.md\n\nWhat is this?");
    assert_eq!(submit["params"]["attachments"], json!([{"path": "/srv/uploads/photo.jpg", "mime": "image/jpeg"}]));
    let items = h.update("the prompt with its image", |u| matches!(u, Update::Items(items) if !items.is_empty())).await;
    let Update::Items(items) = items else { unreachable!() };
    assert_eq!(items[0].text, "What is this?");
    assert_eq!(items[0].attachments, vec!["image:photo.jpg".to_string(), "file:notes.md".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editing_a_message_rewinds_from_its_row() {
    let mut h = Harness::start().await;
    h.update("the conversation list", |u| matches!(u, Update::Sessions(rows) if rows.len() == 1)).await;
    h.engine.send(Command::OpenSession("old-1".into()));
    h.update("the stored history", |u| matches!(u, Update::Items(items) if items.len() == 2)).await;
    h.engine.send(Command::Edit { index: 0, text: "What is in the parent folder?".into() });
    let submit = h.request("prompt.submit").await;
    let p = &submit["params"];
    assert_eq!(p["text"], "What is in the parent folder?");
    assert_eq!(p["truncate_before_row_id"], 41);
    assert_eq!(p["confirm_truncate"], true);
    assert_eq!(p["confirm_empty_truncate"], true);
    assert!(p.get("confirm_deep_truncate").is_none());
    let items = h.update("the rewound transcript", |u| matches!(u, Update::Items(items) if items.len() == 1)).await;
    let Update::Items(items) = items else { unreachable!() };
    assert_eq!(items[0].text, "What is in the parent folder?");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slash_commands_complete_and_run() {
    let mut h = Harness::start().await;
    h.update("the conversation list", |u| matches!(u, Update::Sessions(rows) if rows.len() == 1)).await;
    h.engine.send(Command::OpenSession("old-1".into()));
    h.update("the stored history", |u| matches!(u, Update::Items(items) if items.len() == 2)).await;

    h.engine.send(Command::CompleteSlash("/comp".into()));
    let ask = h.request("complete.slash").await;
    assert_eq!(ask["params"]["text"], "/comp");
    let done = h.update("the suggestions", |u| matches!(u, Update::Completions { items, .. } if !items.is_empty())).await;
    let Update::Completions { items, .. } = done else { unreachable!() };
    assert_eq!(items[0].text, "/compress");

    h.engine.send(Command::Send("/compress".into()));
    let exec = h.request("slash.exec").await;
    assert_eq!(exec["params"]["command"], "compress");
    h.update("the command's output", |u| matches!(u, Update::ItemAppended(item) if item.text.contains("ran compress"))).await;

    h.engine.send(Command::SetReasoning("high".into()));
    let mutate = h.request("session.mutate").await;
    assert_eq!(mutate["params"]["operation"], "reasoning");
    assert_eq!(mutate["params"]["payload"], json!({"effort": "high"}));
    h.update("the new level", |u| matches!(u, Update::Session(view) if view.reasoning == "high")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_conversation_queues_steers_and_tracks_its_tasks() {
    let mut h = Harness::start().await;
    h.update("the conversation list", |u| matches!(u, Update::Sessions(rows) if rows.len() == 1)).await;
    h.engine.send(Command::OpenSession("busy-1".into()));
    h.request("session.resume").await;
    // The snapshot: one queued prompt, the task list, the usage.
    h.update("the queue", |u| matches!(u, Update::Queue(q) if q.len() == 1 && q[0].admission_id == "a-old")).await;
    h.update("the snapshot's usage", |u| matches!(u, Update::Usage(Some(usage)) if usage.context_percent == 25.0)).await;
    // A newer task list replaces it; an older one is ignored.
    h.update("the newer tasks", |u| matches!(u, Update::Todos(t) if t.len() == 2 && t[1].status == "in_progress")).await;
    h.update("the live usage", |u| matches!(u, Update::Usage(Some(usage)) if usage.context_percent == 50.0)).await;
    h.update("a subagent row", |u| matches!(u, Update::ItemAppended(item) if item.kind == ItemKind::Subagent && item.title == "Read the docs")).await;

    // Sending while the turn runs queues the prompt instead of showing it.
    h.engine.send(Command::Send("also add tests".into()));
    let submit = h.request("prompt.submit").await;
    assert_eq!(submit["params"]["text"], "also add tests");
    h.update("the longer queue", |u| matches!(u, Update::Queue(q) if q.len() == 2 && q[1].text == "also add tests")).await;

    h.engine.send(Command::SteerQueued("a-new".into()));
    let steer = h.request("prompt.steer_queued").await;
    assert_eq!(steer["params"]["admission_id"], "a-new");
    h.update("the steer shown", |u| matches!(u, Update::ItemAppended(item) if item.text.contains("also add tests"))).await;

    h.engine.send(Command::CancelQueued { admission_id: "a-old".into(), edit: true });
    h.request("prompt.cancel").await;
    h.update("the text back in the composer", |u| matches!(u, Update::Prefill(text) if text == "and then docs")).await;
    h.update("an empty queue", |u| matches!(u, Update::Queue(q) if q.is_empty())).await;

    h.engine.send(Command::Send("/btw which port?".into()));
    let btw = h.request("prompt.btw").await;
    assert_eq!(btw["params"]["text"], "which port?");
    h.update("the side answer", |u| matches!(u, Update::ItemAppended(item) if item.text.contains("Port 9120."))).await;
}
