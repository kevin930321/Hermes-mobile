//! The client engine: one actor that owns the connection to a gateway and the state the UI
//! shows. The UI sends [`Command`]s and receives [`Update`]s; nothing here knows about widgets.
//!
//! All network work runs in spawned tasks that report back as messages, so the actor's own
//! handlers never wait and its state needs no locks.

use crate::api::Api;
use crate::auth::{self, AuthError};
use crate::model::{Change, Item, ItemKind, Transcript};
use crate::protocol::{
    data_url_bytes, error_frame, parse_completions, parse_incoming, parse_model_options, parse_profiles, parse_prompt, parse_request_prompt,
    parse_session_rows, parse_snapshot, parse_todos, parse_usage, request_frame, result_frame, Agent, Completion, Incoming, Prompt, ProviderModels, Queued,
    RpcError, SessionRow, Snapshot, Todo, Usage, CLIENT_NAME,
};
use crate::store::{AuthMode, Saved, Settings, Store};
use crate::util::{clip, encode_component, normalize_base_url, uuid_v4, ws_url};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::tungstenite::Message;

/// An image to send with a message.
#[derive(Debug, Clone)]
pub struct Upload {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// What the UI asks for.
#[derive(Debug, Clone)]
pub enum Command {
    /// Ask a gateway how it wants this client to sign in.
    Probe {
        url: String,
    },
    SignInPassword {
        url: String,
        provider: String,
        username: String,
        password: String,
    },
    /// A deployment session token; an empty token connects to a gateway whose gate is off.
    SignInToken {
        url: String,
        token: String,
    },
    /// Sign in through the system browser (any interactive provider).
    SignInBrowser {
        url: String,
        provider: String,
    },
    CancelSignIn,
    SignOut,
    /// Dial again now instead of waiting out the backoff (the app came back to the foreground).
    Reconnect,
    RefreshSessions,
    Search(String),
    /// Switch to another agent (Hermes profile): its conversations, its new chats.
    SelectAgent(String),
    OpenSession(String),
    NewSession,
    Send(String),
    /// A message with images.
    SendWithImages {
        text: String,
        images: Vec<Upload>,
        /// Any other files (documents, code, data), staged for the agent to read.
        files: Vec<Upload>,
    },
    /// A request to the gateway's REST surface; answered with [`Update::Api`].
    Api(Api),
    /// Replace the person's message at transcript `index` and run the conversation again from it.
    Edit {
        index: usize,
        text: String,
    },
    /// Run the last message again.
    Retry,
    /// Suggest completions for a `/` command being typed.
    CompleteSlash(String),
    /// The reasoning level (`low`, `medium`, `high`, …) for the open conversation or the next new one.
    SetReasoning(String),
    /// Fast mode on or off for the open conversation (or the next new one).
    SetFast(bool),
    /// Hand a queued prompt to the running turn now.
    SteerQueued(String),
    /// Take a queued prompt back (`edit`: into the composer).
    CancelQueued {
        admission_id: String,
        edit: bool,
    },
    Archive {
        id: String,
    },
    /// Read a file on the gateway's machine (one a reply handed over, one a message carried):
    /// to show it (`download` false) or to save it on the device.
    FetchFile {
        path: String,
        download: bool,
    },
    Interrupt,
    Approve {
        choice: String,
    },
    Clarify {
        answer: String,
    },
    Rename {
        id: String,
        title: String,
    },
    Delete {
        id: String,
    },
    Pin {
        id: String,
        pinned: bool,
    },
    LoadModels,
    SetModel {
        provider: String,
        model: String,
    },
    SetTheme(String),
    SetChatScale(f32),
    SetLanguage(String),
    SetArtwork(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    SignedOut,
    Connecting,
    Online,
    Reconnecting,
}

/// The open conversation's header.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionView {
    /// Stored id; empty for a new chat that has not been sent to yet.
    pub id: String,
    pub title: String,
    pub model: String,
    pub workspace: String,
    pub running: bool,
    pub loading: bool,
    /// The transient line under a running turn ("Preparing read_file…").
    pub status: String,
    /// Rows of older history that were not loaded.
    pub omitted: usize,
    /// The reasoning level the conversation runs with; empty: the model's default.
    pub reasoning: String,
    /// The conversation's working folder on the gateway's machine (empty: not known).
    pub cwd: String,
    /// Fast mode (a faster service tier) is on.
    pub fast: bool,
}

/// What the UI is told.
#[derive(Debug, Clone)]
pub enum Update {
    Phase(Phase),
    Settings(Settings),
    Connection {
        url: String,
        user: String,
        version: String,
    },
    Probe(Result<auth::Probe, String>),
    SignInBusy(bool),
    SignInError(String),
    /// Open this address in the system browser (a browser sign-in).
    OpenUrl(String),
    Toast(String),
    Sessions(Vec<SessionRow>),
    Session(SessionView),
    Items(Vec<Item>),
    ItemAppended(Item),
    ItemUpdated(usize, Item),
    Prompt(Option<Prompt>),
    /// The gateway's agents and which one is picked (new chats go to it, its chats are listed).
    Agents {
        agents: Vec<Agent>,
        selected: String,
    },
    /// An agent's avatar image (PNG, JPEG, WebP or GIF bytes).
    Avatar {
        profile: String,
        data: Vec<u8>,
    },
    Models {
        providers: Vec<ProviderModels>,
        model: String,
        provider: String,
    },
    /// Suggestions for the `/` command in `text`, replacing from byte `replace_from`.
    Completions {
        text: String,
        items: Vec<Completion>,
        replace_from: usize,
    },
    /// Put this in the composer (a command that fills in a prompt).
    Prefill(String),
    /// The agent's task list for the open conversation (empty: none).
    Todos(Vec<Todo>),
    /// Prompts waiting behind the running turn.
    Queue(Vec<Queued>),
    /// What the open conversation has used (none: not known yet).
    Usage(Option<Usage>),
    /// The answer to a [`Command::Api`] request: its JSON, or why it failed.
    Api {
        call: Api,
        result: Result<Value, String>,
    },
    /// A file asked for with [`Command::FetchFile`].
    File {
        path: String,
        name: String,
        mime: String,
        bytes: Vec<u8>,
        download: bool,
    },
    /// A file asked for with [`Command::FetchFile`] could not be read.
    FileFailed {
        path: String,
        message: String,
        download: bool,
    },
    /// The open conversation's turn ended: what to say if the person is not looking.
    TurnFinished {
        title: String,
        text: String,
    },
}

enum RestOp {
    Rename {
        id: String,
        title: String,
    },
    /// A sidebar flag: `pinned` or `archived`.
    Flag {
        id: String,
        key: &'static str,
        value: bool,
    },
    Delete {
        id: String,
    },
}

enum Internal {
    Probed(Result<auth::Probe, String>),
    SignedIn(Result<Saved, String>),
    BrowserUrl(String),
    Tokens(u64, Saved),
    WsOpen(u64, UnboundedSender<String>),
    WsFrame(u64, String),
    WsClosed(u64, String),
    AuthExpired(u64, String),
    HandshakeTimeout(u64),
    Reconnect(u64),
    ApiDone {
        call: Api,
        result: Result<Value, String>,
    },
    Fetched {
        path: String,
        download: bool,
        result: Result<(String, Vec<u8>), String>,
    },
    Rest {
        /// A conversation that left the list, and whether it was deleted (else archived).
        deleted: Option<(String, bool)>,
        result: Result<(), String>,
    },
    /// Try the waiting submit again (the session was still busy).
    Resubmit(u64),
    /// `/api/profiles/sessions`: every agent's conversations, and each agent's total.
    Listed {
        query: String,
        result: Result<(Vec<SessionRow>, HashMap<String, i64>), String>,
    },
}

enum Msg {
    Cmd(Command),
    Int(Internal),
}

enum Pending {
    Hello,
    Describe,
    List,
    Profiles,
    Avatar(String),
    Resume {
        stored_id: String,
    },
    Create,
    Attach,
    AttachFile,
    Submit,
    Slash,
    Complete(String),
    SetReasoning(String),
    Interrupt,
    /// Stop the running turn, then send what is waiting (an edit cannot be queued behind it).
    InterruptThenSend,
    Respond,
    Steer(String),
    CancelQueued {
        admission_id: String,
        edit: bool,
    },
    Btw(String),
    Models,
    SetModel {
        model: String,
        provider: String,
    },
    Quiet,
}

#[derive(Debug, Clone, Default)]
struct Current {
    /// The agent (profile) the conversation belongs to; empty when the gateway has no agents list.
    profile: String,
    stored_id: String,
    live_id: String,
    subscription: String,
    title: String,
    model: String,
    workspace: String,
    cwd: String,
    fast: bool,
    running: bool,
    loading: bool,
    status: String,
    generation: i64,
    revision: i64,
    reasoning: String,
}

/// Where a rewind cuts the stored conversation.
#[derive(Debug, Clone)]
struct Rewind {
    row_id: Option<i64>,
    ordinal: usize,
    /// More than the last turn goes (the desktop asks first; the person already did here).
    deep: bool,
}

/// A message on its way: images still to upload, then a submit or a command.
#[derive(Debug, Clone)]
struct Outgoing {
    text: String,
    images: Vec<Upload>,
    attachments: Vec<Value>,
    rewind: Option<Rewind>,
    tries: u32,
    /// Sent while a turn runs: the gateway holds it in the queue, it is not shown yet.
    queued: bool,
    /// Other files, staged with `file.attach` one by one.
    files: Vec<Upload>,
    /// The `@file:` refs the staged files answered with, sent ahead of the text.
    refs: Vec<String>,
}

/// A handle to the running engine.
#[derive(Clone)]
pub struct Engine {
    tx: UnboundedSender<Msg>,
}

type Emit = Box<dyn Fn(Update) + Send + 'static>;

impl Engine {
    /// Start the engine on its own thread with its own runtime. `data_dir` is where the sign-in
    /// and settings are kept; `on_update` is called from the engine's thread.
    pub fn start(data_dir: Option<PathBuf>, on_update: impl Fn(Update) + Send + 'static) -> Engine {
        let (tx, rx) = unbounded_channel();
        let actor_tx = tx.clone();
        std::thread::Builder::new()
            .name("hermes-engine".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("the engine's runtime starts");
                runtime.block_on(Actor::new(data_dir, actor_tx, Box::new(on_update)).run(rx));
            })
            .expect("the engine's thread starts");
        Engine { tx }
    }

    /// Start the engine as a task on the current Tokio runtime (tests, hosts that already run one).
    pub fn start_on_current_runtime(data_dir: Option<PathBuf>, on_update: impl Fn(Update) + Send + 'static) -> Engine {
        let (tx, rx) = unbounded_channel();
        tokio::spawn(Actor::new(data_dir, tx.clone(), Box::new(on_update)).run(rx));
        Engine { tx }
    }

    pub fn send(&self, command: Command) {
        let _ = self.tx.send(Msg::Cmd(command));
    }
}

struct Actor {
    tx: UnboundedSender<Msg>,
    emit: Emit,
    store: Store,
    http: reqwest::Client,
    phase: Phase,
    /// Bumped for every dial; messages from an older connection are dropped by it.
    gen: u64,
    ws: Option<UnboundedSender<String>>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    handshaken: bool,
    /// The gateway does not speak `runtime.describe`: an older server with the plain method set.
    legacy: bool,
    create_sources: Vec<String>,
    create_params: Vec<String>,
    sessions: Vec<SessionRow>,
    query: String,
    list_stale: bool,
    last_list: Instant,
    cur: Option<Current>,
    transcript: Transcript,
    prompt: Option<Prompt>,
    resume_after_connect: Option<String>,
    attempt: u32,
    dirty: BTreeSet<usize>,
    last_frame: Instant,
    /// The model the next new chat starts with, when one was picked before the first message.
    draft_model: Option<(String, String)>,
    default_model: String,
    version: String,
    sign_in: Option<tokio::task::JoinHandle<()>>,
    agents: Vec<Agent>,
    /// The picked agent's profile name.
    agent: String,
    /// Picked by the person (or remembered from last time), not guessed.
    agent_chosen: bool,
    /// Agent totals from the cross-profile list.
    totals: HashMap<String, i64>,
    /// `/api/profiles/sessions` answered before (None: not tried yet); without it the list comes
    /// from the socket, one agent at a time.
    rest_list: Option<bool>,
    avatars_asked: HashSet<String>,
    outgoing: Option<Outgoing>,
    /// The reasoning level the next new chat starts with.
    draft_reasoning: String,
    /// Fast mode for the next new chat.
    draft_fast: bool,
    /// The latest text completions were asked for; older answers are dropped.
    completing: String,
    /// The open conversation's task list and its revision (older snapshots are dropped).
    todos: Vec<Todo>,
    todo_rev: i64,
    /// Prompts the gateway holds behind the running turn.
    queue: Vec<Queued>,
    usage: Option<Usage>,
}

fn workspace_label(cwd: &str) -> String {
    cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

impl Actor {
    fn new(data_dir: Option<PathBuf>, tx: UnboundedSender<Msg>, emit: Emit) -> Self {
        // Both TLS stacks in the dependency tree are told to use ring; without a process default
        // the WebSocket connector would have nothing to pick when more than one is compiled in.
        let _ = rustls::crypto::ring::default_provider().install_default();
        Actor {
            tx,
            emit,
            store: Store::open(data_dir),
            http: auth::http_client(false),
            phase: Phase::SignedOut,
            gen: 0,
            ws: None,
            next_id: 0,
            pending: HashMap::new(),
            handshaken: false,
            legacy: false,
            create_sources: Vec::new(),
            create_params: Vec::new(),
            sessions: Vec::new(),
            query: String::new(),
            list_stale: false,
            last_list: Instant::now(),
            cur: None,
            transcript: Transcript::new(),
            prompt: None,
            resume_after_connect: None,
            attempt: 0,
            dirty: BTreeSet::new(),
            last_frame: Instant::now(),
            draft_model: None,
            default_model: String::new(),
            version: String::new(),
            sign_in: None,
            agents: Vec::new(),
            agent: String::new(),
            agent_chosen: false,
            totals: HashMap::new(),
            rest_list: None,
            avatars_asked: HashSet::new(),
            outgoing: None,
            draft_reasoning: String::new(),
            draft_fast: false,
            completing: String::new(),
            todos: Vec::new(),
            todo_rev: -1,
            queue: Vec::new(),
            usage: None,
        }
    }

    async fn run(mut self, mut rx: UnboundedReceiver<Msg>) {
        self.boot();
        let mut tick = tokio::time::interval(Duration::from_millis(45));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut slow = tokio::time::interval(Duration::from_secs(20));
        slow.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(Msg::Cmd(command)) => self.on_command(command),
                    Some(Msg::Int(internal)) => self.on_internal(internal),
                    None => break,
                },
                _ = tick.tick() => self.flush(),
                _ = slow.tick() => self.heartbeat(),
            }
        }
    }

    fn emit(&self, update: Update) {
        (self.emit)(update);
    }

    fn internal(&self, internal: Internal) {
        let _ = self.tx.send(Msg::Int(internal));
    }

    fn set_phase(&mut self, phase: Phase) {
        if self.phase != phase {
            self.phase = phase;
            self.emit(Update::Phase(phase));
        }
    }

    fn boot(&mut self) {
        self.emit(Update::Settings(self.store.settings().clone()));
        match self.store.connection().cloned() {
            Some(saved) => {
                self.emit(Update::Connection { url: saved.url.clone(), user: saved.user.clone(), version: String::new() });
                self.phase = Phase::Connecting;
                self.emit(Update::Phase(Phase::Connecting));
                self.emit(Update::Session(self.view()));
                self.start_connection();
            }
            None => self.emit(Update::Phase(Phase::SignedOut)),
        }
    }

    // ---- connection -------------------------------------------------------------------------

    fn start_connection(&mut self) {
        let Some(saved) = self.store.connection().cloned() else {
            self.set_phase(Phase::SignedOut);
            return;
        };
        self.gen += 1;
        self.ws = None;
        self.pending.clear();
        self.handshaken = false;
        tokio::spawn(run_connection(self.gen, saved, self.http.clone(), self.tx.clone()));
    }

    fn drop_connection(&mut self) {
        self.gen += 1;
        self.ws = None;
        self.pending.clear();
        self.handshaken = false;
    }

    fn send_raw(&self, frame: String) -> bool {
        match &self.ws {
            Some(ws) => ws.send(frame).is_ok(),
            None => false,
        }
    }

    fn request(&mut self, method: &str, params: Value, pending: Pending) -> bool {
        self.next_id += 1;
        let id = self.next_id;
        if self.send_raw(request_frame(id, method, params)) {
            self.pending.insert(id, pending);
            true
        } else {
            false
        }
    }

    fn begin_handshake(&mut self, folded: bool) {
        if self.handshaken || self.ws.is_none() {
            return;
        }
        self.handshaken = true;
        let capabilities = json!({
            "server_requests": true,
            "client": {"name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION")},
        });
        if folded {
            self.request("client.hello", json!({"capabilities": capabilities}), Pending::Hello);
        } else {
            self.request("client.capabilities", capabilities, Pending::Hello);
        }
        self.request("runtime.describe", json!({}), Pending::Describe);
    }

    fn after_describe(&mut self) {
        self.attempt = 0;
        self.set_phase(Phase::Online);
        if self.legacy {
            self.request_list();
            self.request_models();
        } else {
            // The list and the models are per agent: they follow once the agents are known.
            self.request("profiles.list", json!({}), Pending::Profiles);
        }
        let wanted = self.resume_after_connect.take().or_else(|| self.cur.as_ref().filter(|c| !c.stored_id.is_empty()).map(|c| c.stored_id.clone()));
        if let Some(id) = wanted {
            self.request_resume(&id);
        }
    }

    /// The profile a request about the open conversation (or a new one) carries.
    fn profile_for(&self, cur: Option<&Current>) -> Option<String> {
        if self.legacy || self.agents.is_empty() {
            return None;
        }
        let profile = cur.map(|c| c.profile.clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| self.agent.clone());
        (!profile.is_empty()).then_some(profile)
    }

    fn request_models(&mut self) {
        // Only providers the person configured, as the desktop's chat picker shows them.
        let mut params = json!({"explicit_only": true});
        match self.cur.as_ref().filter(|c| !c.live_id.is_empty()) {
            // A session's catalog is scoped by the session itself.
            Some(cur) => params["session_id"] = json!(cur.live_id),
            None => {
                if let Some(profile) = self.profile_for(None) {
                    params["profile"] = json!(profile);
                }
            }
        }
        self.request("model.options", params, Pending::Models);
    }

    fn request_list(&mut self) {
        self.list_stale = false;
        self.last_list = Instant::now();
        if self.rest_list != Some(false) && !self.legacy {
            if let Some(saved) = self.store.connection().cloned() {
                let (http, tx, gen, query) = (self.http.clone(), self.tx.clone(), self.gen, self.query.trim().to_string());
                tokio::spawn(async move {
                    let result = list_all_profiles(&http, saved, &query, &tx, gen).await;
                    let _ = tx.send(Msg::Int(Internal::Listed { query, result }));
                });
                return;
            }
        }
        self.request_list_ws();
    }

    fn request_list_ws(&mut self) {
        let mut params = json!({"limit": 80});
        if !self.legacy {
            params["scope"] = json!("stored");
            params["picker"] = json!(true);
            if !self.query.trim().is_empty() {
                params["query"] = json!(self.query.trim());
            }
            if let Some(profile) = self.profile_for(None) {
                params["profile"] = json!(profile);
            }
        }
        self.request("session.list", params, Pending::List);
    }

    fn request_resume(&mut self, stored_id: &str) {
        let mut params = json!({"session_id": stored_id});
        if !self.legacy {
            params["display_projection"] = json!(true);
        }
        let cur = self.cur.as_ref().filter(|c| c.stored_id == stored_id);
        if let Some(profile) = self.profile_for(cur) {
            params["profile"] = json!(profile);
        }
        self.request("session.resume", params, Pending::Resume { stored_id: stored_id.to_string() });
    }

    /// The sidebar shows the picked agent's conversations.
    fn emit_sessions(&self) {
        let rows: Vec<SessionRow> = if self.agents.is_empty() {
            self.sessions.clone()
        } else {
            self.sessions.iter().filter(|s| s.profile.is_empty() || s.profile == self.agent).cloned().collect()
        };
        self.emit(Update::Sessions(rows));
    }

    fn emit_agents(&self) {
        let agents: Vec<Agent> = self
            .agents
            .iter()
            .map(|a| {
                let listed = self.sessions.iter().filter(|s| s.profile == a.name).count() as i64;
                Agent { chats: self.totals.get(&a.name).copied().unwrap_or(listed).max(listed), ..a.clone() }
            })
            .collect();
        self.emit(Update::Agents { agents, selected: self.agent.clone() });
    }

    fn set_agent(&mut self, name: String, chosen: bool) {
        if name == self.agent {
            self.agent_chosen |= chosen;
            return;
        }
        self.agent = name.clone();
        self.agent_chosen |= chosen;
        if chosen {
            self.store.update_settings(|s| s.agent = name);
        }
        self.emit_agents();
        self.emit_sessions();
        if self.cur.is_none() {
            // A new chat goes to the picked agent, with that agent's models.
            self.draft_model = None;
            self.emit_view();
            self.request_models();
        }
    }

    fn heartbeat(&mut self) {
        if self.ws.is_none() {
            return;
        }
        if self.last_frame.elapsed() > Duration::from_secs(70) {
            // Nothing for over three heartbeats: the socket is dead without having said so.
            // Dropping the sender ends the connection task, whose close report starts the redial.
            self.ws = None;
            return;
        }
        self.request("ping", json!({}), Pending::Quiet);
    }

    fn flush(&mut self) {
        if !self.dirty.is_empty() {
            let dirty = std::mem::take(&mut self.dirty);
            for idx in dirty {
                if let Some(item) = self.transcript.items.get(idx) {
                    self.emit(Update::ItemUpdated(idx, item.clone()));
                }
            }
        }
        if self.list_stale && self.phase == Phase::Online && self.last_list.elapsed() > Duration::from_millis(1200) {
            self.request_list();
        }
    }

    // ---- state the UI sees ------------------------------------------------------------------

    fn view(&self) -> SessionView {
        match &self.cur {
            Some(cur) => SessionView {
                id: cur.stored_id.clone(),
                title: cur.title.clone(),
                model: cur.model.clone(),
                workspace: cur.workspace.clone(),
                cwd: cur.cwd.clone(),
                fast: cur.fast,
                running: cur.running,
                loading: cur.loading,
                status: cur.status.clone(),
                omitted: self.transcript.omitted,
                reasoning: cur.reasoning.clone(),
            },
            None => SessionView {
                model: self.draft_model.as_ref().map(|m| m.1.clone()).unwrap_or_else(|| self.default_model.clone()),
                reasoning: self.draft_reasoning.clone(),
                fast: self.draft_fast,
                ..Default::default()
            },
        }
    }

    fn emit_view(&self) {
        self.emit(Update::Session(self.view()));
    }

    fn toast(&self, message: impl Into<String>) {
        self.emit(Update::Toast(message.into()));
    }

    fn apply_changes(&mut self, changes: Vec<Change>) {
        for change in changes {
            match change {
                Change::Reset => {
                    self.dirty.clear();
                    self.emit(Update::Items(self.transcript.items.clone()));
                }
                Change::Appended(idx) => {
                    if let Some(item) = self.transcript.items.get(idx) {
                        self.emit(Update::ItemAppended(item.clone()));
                    }
                }
                Change::Updated(idx) => {
                    self.dirty.insert(idx);
                }
            }
        }
    }

    fn reset_conversation(&mut self) {
        self.transcript.clear();
        self.dirty.clear();
        self.prompt = None;
        self.emit(Update::Items(Vec::new()));
        self.emit(Update::Prompt(None));
        self.set_side_state(None, Vec::new(), None);
    }

    /// The task list, the queue and the usage that come with a conversation.
    fn set_side_state(&mut self, todos: Option<(i64, Vec<Todo>)>, queue: Vec<Queued>, usage: Option<Usage>) {
        let (revision, todos) = todos.unwrap_or((-1, Vec::new()));
        self.todo_rev = revision;
        self.todos = todos;
        self.queue = queue;
        self.usage = usage;
        self.emit(Update::Todos(self.todos.clone()));
        self.emit(Update::Queue(self.queue.clone()));
        self.emit(Update::Usage(self.usage.clone()));
    }

    fn take_todos(&mut self, state: Option<(i64, Vec<Todo>)>) {
        if let Some((revision, todos)) = state {
            if revision >= self.todo_rev && todos != self.todos {
                self.todo_rev = revision;
                self.todos = todos;
                self.emit(Update::Todos(self.todos.clone()));
            } else {
                self.todo_rev = self.todo_rev.max(revision);
            }
        }
    }

    /// The live session id and the profile a request about the open conversation carries.
    fn live(&self) -> Option<(String, Option<String>)> {
        let cur = self.cur.as_ref().filter(|c| !c.live_id.is_empty())?;
        Some((cur.live_id.clone(), self.profile_for(Some(cur))))
    }

    fn set_fast(&mut self, on: bool) {
        match self.live() {
            None => {
                self.draft_fast = on;
                self.emit_view();
            }
            Some((live, _)) => {
                if let Some(cur) = self.cur.as_mut() {
                    cur.fast = on;
                }
                self.emit_view();
                let params = json!({"session_id": live, "key": "fast", "value": if on { "fast" } else { "normal" }});
                self.request("config.set", params, Pending::Quiet);
            }
        }
    }

    fn steer_queued(&mut self, admission_id: String) {
        let Some((live, profile)) = self.live() else { return };
        let mut params = json!({"session_id": live, "admission_id": admission_id});
        if let Some(profile) = profile {
            params["profile"] = json!(profile);
        }
        self.request("prompt.steer_queued", params, Pending::Steer(admission_id));
    }

    fn cancel_queued(&mut self, admission_id: String, edit: bool) {
        let Some((live, _)) = self.live() else { return };
        let params = json!({"session_id": live, "admission_id": admission_id});
        self.request("prompt.cancel", params, Pending::CancelQueued { admission_id, edit });
    }

    /// `/btw`: a side question a detached agent answers without touching the conversation.
    fn ask_aside(&mut self, question: String) {
        let Some((live, profile)) = self.live() else {
            self.toast("Open a conversation to ask a side question");
            return;
        };
        let mut params = json!({"session_id": live, "text": question});
        if let Some(profile) = profile {
            params["profile"] = json!(profile);
        }
        self.request("prompt.btw", params, Pending::Btw(question));
    }

    fn detach_current(&mut self) {
        let Some(cur) = &self.cur else { return };
        if self.legacy || cur.live_id.is_empty() || cur.subscription.is_empty() {
            return;
        }
        let params = json!({"session_id": cur.live_id, "subscription_id": cur.subscription});
        self.request("session.detach", params, Pending::Quiet);
    }

    // ---- commands ---------------------------------------------------------------------------

    fn on_command(&mut self, command: Command) {
        match command {
            Command::Probe { url } => match normalize_base_url(&url) {
                Ok(base) => {
                    self.store.update_settings(|s| s.last_url = base.clone());
                    let (http, tx) = (self.http.clone(), self.tx.clone());
                    tokio::spawn(async move {
                        let result = auth::probe(&http, &base).await;
                        let _ = tx.send(Msg::Int(Internal::Probed(result)));
                    });
                }
                Err(message) => self.emit(Update::Probe(Err(message))),
            },
            Command::SignInPassword { url, provider, username, password } => {
                let Some(base) = self.sign_in_base(&url) else { return };
                self.store.update_settings(|s| s.last_user = username.clone());
                self.spawn_sign_in(async move {
                    let tokens = auth::password_login(&base, &provider, &username, &password).await?;
                    Ok(Saved {
                        url: base,
                        mode: AuthMode::Bearer,
                        provider: if tokens.provider.is_empty() { provider } else { tokens.provider },
                        user: if tokens.user_id.is_empty() { username } else { tokens.user_id },
                        access_token: tokens.access_token,
                        refresh_token: tokens.refresh_token,
                        expires_at: tokens.expires_at,
                        session_token: String::new(),
                    })
                });
            }
            Command::SignInToken { url, token } => {
                let Some(base) = self.sign_in_base(&url) else { return };
                let http = self.http.clone();
                let token = token.trim().to_string();
                self.spawn_sign_in(async move {
                    if token.is_empty() {
                        let probe = auth::probe(&http, &base).await?;
                        if probe.auth_required {
                            return Err("This gateway requires a sign-in".into());
                        }
                        return Ok(Saved { url: base, mode: AuthMode::None, ..Default::default() });
                    }
                    let user = auth::who_am_i(&http, &base, &token).await.map_err(|e| e.message().to_string())?;
                    Ok(Saved { url: base, mode: AuthMode::Token, provider: "session-token".into(), user, session_token: token, ..Default::default() })
                });
            }
            Command::SignInBrowser { url, provider } => {
                let Some(base) = self.sign_in_base(&url) else { return };
                let (http, tx) = (self.http.clone(), self.tx.clone());
                self.spawn_sign_in(async move {
                    let login = auth::BrowserLogin::start(&base, &provider).await?;
                    let _ = tx.send(Msg::Int(Internal::BrowserUrl(login.url.clone())));
                    let tokens = login.finish(&http).await?;
                    Ok(Saved {
                        url: base,
                        mode: AuthMode::Bearer,
                        provider: if tokens.provider.is_empty() { provider } else { tokens.provider },
                        user: tokens.user_id,
                        access_token: tokens.access_token,
                        refresh_token: tokens.refresh_token,
                        expires_at: tokens.expires_at,
                        session_token: String::new(),
                    })
                });
            }
            Command::CancelSignIn => {
                if let Some(task) = self.sign_in.take() {
                    task.abort();
                }
                self.emit(Update::SignInBusy(false));
            }
            Command::SignOut => {
                self.drop_connection();
                self.store.set_connection(None);
                self.cur = None;
                self.sessions.clear();
                self.query.clear();
                self.draft_model = None;
                self.default_model.clear();
                self.resume_after_connect = None;
                self.agents.clear();
                self.agent.clear();
                self.agent_chosen = false;
                self.totals.clear();
                self.rest_list = None;
                self.avatars_asked.clear();
                self.reset_conversation();
                self.emit(Update::Sessions(Vec::new()));
                self.emit(Update::Agents { agents: Vec::new(), selected: String::new() });
                self.emit_view();
                self.set_phase(Phase::SignedOut);
            }
            Command::Reconnect => {
                if self.phase != Phase::SignedOut && self.ws.is_none() {
                    self.attempt = 0;
                    self.start_connection();
                } else if self.ws.is_some() {
                    // Find out now whether the socket survived the time in the background.
                    self.request("ping", json!({}), Pending::Quiet);
                    self.list_stale = true;
                }
            }
            Command::RefreshSessions => self.request_list(),
            Command::Search(query) => {
                if self.query != query {
                    self.query = query;
                    self.request_list();
                }
            }
            Command::SelectAgent(name) => {
                if self.agents.iter().any(|a| a.name == name) {
                    self.set_agent(name, true);
                }
            }
            Command::OpenSession(id) => self.open_session(id),
            Command::NewSession => {
                self.detach_current();
                self.cur = None;
                self.reset_conversation();
                self.emit_view();
            }
            Command::Send(text) => self.send_prompt(text, Vec::new(), Vec::new()),
            Command::SendWithImages { text, images, files } => self.send_prompt(text, images, files),
            Command::Api(call) => self.call_api(call),
            Command::Edit { index, text } => self.edit_message(index, text),
            Command::Retry => {
                let last = self.transcript.items.iter().rposition(|i| i.kind == ItemKind::User);
                match last {
                    Some(index) => {
                        let text = self.transcript.items[index].as_sent();
                        self.edit_message(index, text);
                    }
                    None => self.toast("Nothing to retry yet"),
                }
            }
            Command::CompleteSlash(text) => {
                self.completing = text.clone();
                let token = text.trim_start();
                if !token.starts_with('/') || token.contains(char::is_whitespace) || self.ws.is_none() {
                    self.emit(Update::Completions { text, items: Vec::new(), replace_from: 0 });
                    return;
                }
                let mut params = json!({"text": text});
                if let Some(cur) = self.cur.as_ref().filter(|c| !c.live_id.is_empty()) {
                    params["session_id"] = json!(cur.live_id);
                }
                if let Some(profile) = self.profile_for(self.cur.as_ref()) {
                    params["profile"] = json!(profile);
                }
                self.request("complete.slash", params, Pending::Complete(text));
            }
            Command::SetReasoning(effort) => self.set_reasoning(effort),
            Command::Interrupt => {
                let Some(cur) = &self.cur else { return };
                if cur.live_id.is_empty() {
                    return;
                }
                let mut params = json!({"session_id": cur.live_id});
                if !self.legacy {
                    params["execution_generation"] = json!(cur.generation);
                }
                if let Some(profile) = self.profile_for(self.cur.as_ref()) {
                    params["profile"] = json!(profile);
                }
                self.request("session.interrupt", params, Pending::Interrupt);
            }
            Command::Approve { choice } => self.answer_prompt(false, choice),
            Command::Clarify { answer } => self.answer_prompt(true, answer),
            Command::Rename { id, title } => {
                let title = title.trim().to_string();
                if !title.is_empty() {
                    self.spawn_rest(RestOp::Rename { id, title });
                }
            }
            Command::Pin { id, pinned } => self.spawn_rest(RestOp::Flag { id, key: "pinned", value: pinned }),
            Command::Archive { id } => self.spawn_rest(RestOp::Flag { id, key: "archived", value: true }),
            Command::SteerQueued(admission_id) => self.steer_queued(admission_id),
            Command::SetFast(on) => self.set_fast(on),
            Command::FetchFile { path, download } => self.fetch_file(path, download),
            Command::CancelQueued { admission_id, edit } => self.cancel_queued(admission_id, edit),
            Command::Delete { id } => self.spawn_rest(RestOp::Delete { id }),
            Command::LoadModels => self.request_models(),
            Command::SetModel { provider, model } => self.set_model(provider, model),
            Command::SetTheme(theme) => self.store.update_settings(|s| s.theme = theme),
            Command::SetChatScale(scale) => self.store.update_settings(|s| s.chat_scale = scale.clamp(0.8, 1.6)),
            Command::SetLanguage(language) => self.store.update_settings(|s| s.language = language),
            Command::SetArtwork(index) => self.store.update_settings(|s| s.artwork = index),
        }
    }

    fn sign_in_base(&mut self, url: &str) -> Option<String> {
        match normalize_base_url(url) {
            Ok(base) => {
                self.store.update_settings(|s| s.last_url = base.clone());
                Some(base)
            }
            Err(message) => {
                self.emit(Update::SignInError(message));
                None
            }
        }
    }

    fn spawn_sign_in(&mut self, work: impl std::future::Future<Output = Result<Saved, String>> + Send + 'static) {
        if let Some(task) = self.sign_in.take() {
            task.abort();
        }
        self.emit(Update::SignInBusy(true));
        let tx = self.tx.clone();
        self.sign_in = Some(tokio::spawn(async move {
            let result = work.await;
            let _ = tx.send(Msg::Int(Internal::SignedIn(result)));
        }));
    }

    fn spawn_rest(&mut self, op: RestOp) {
        let Some(saved) = self.store.connection().cloned() else { return };
        let id = match &op {
            RestOp::Rename { id, .. } | RestOp::Flag { id, .. } | RestOp::Delete { id } => id.clone(),
        };
        let profile = self.sessions.iter().find(|s| s.id == id).map(|s| s.profile.clone()).filter(|p| !p.is_empty()).or_else(|| self.profile_for(None));
        let (http, tx, gen) = (self.http.clone(), self.tx.clone(), self.gen);
        tokio::spawn(async move {
            // Gone from the list: deleted, or archived (the list leaves archived chats out).
            let deleted = match &op {
                RestOp::Delete { id } => Some((id.clone(), true)),
                RestOp::Flag { id, key: "archived", value: true } => Some((id.clone(), false)),
                _ => None,
            };
            let result = rest_mutation(&http, saved, op, profile, &tx, gen).await;
            let _ = tx.send(Msg::Int(Internal::Rest { deleted, result }));
        });
    }

    fn call_api(&mut self, call: Api) {
        let Some(saved) = self.store.connection().cloned() else {
            self.emit(Update::Api { call, result: Err("Not signed in".into()) });
            return;
        };
        let profile = self.profile_for(self.cur.as_ref()).or_else(|| Some(self.agent.clone()).filter(|a| !a.is_empty()));
        let (http, tx, gen) = (self.http.clone(), self.tx.clone(), self.gen);
        tokio::spawn(async move {
            let result = api_request(&http, saved, &call, profile, &tx, gen).await;
            let _ = tx.send(Msg::Int(Internal::ApiDone { call, result }));
        });
    }

    fn fetch_file(&mut self, path: String, download: bool) {
        let Some(saved) = self.store.connection().cloned() else { return };
        let profile = self.profile_for(self.cur.as_ref());
        let (http, tx, gen) = (self.http.clone(), self.tx.clone(), self.gen);
        tokio::spawn(async move {
            let result = fetch_remote_file(&http, saved, &path, profile, &tx, gen).await;
            let _ = tx.send(Msg::Int(Internal::Fetched { path, download, result }));
        });
    }

    fn open_session(&mut self, id: String) {
        if id.is_empty() {
            return;
        }
        if self.cur.as_ref().map(|c| c.stored_id == id && !c.loading).unwrap_or(false) {
            return;
        }
        self.detach_current();
        let row = self.sessions.iter().find(|s| s.id == id);
        let title = row.map(|s| s.title.clone()).unwrap_or_default();
        let profile = row.map(|s| s.profile.clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| self.agent.clone());
        self.cur = Some(Current { profile, stored_id: id.clone(), title, loading: true, ..Default::default() });
        self.reset_conversation();
        self.emit_view();
        if self.ws.is_some() && self.phase == Phase::Online {
            self.request_resume(&id);
        } else {
            self.resume_after_connect = Some(id);
        }
    }

    fn send_prompt(&mut self, text: String, images: Vec<Upload>, files: Vec<Upload>) {
        let text = text.trim().to_string();
        if text.is_empty() && images.is_empty() && files.is_empty() {
            return;
        }
        if self.ws.is_none() || self.phase != Phase::Online {
            self.toast("Not connected to the gateway yet");
            return;
        }
        if self.outgoing.is_some() {
            self.toast("The previous message is still being sent");
            return;
        }
        if self.cur.as_ref().map(|c| c.loading).unwrap_or(false) {
            self.toast("This conversation is still opening");
            return;
        }
        // A few commands are the app's own: they act on the conversation, not through it.
        if images.is_empty() && files.is_empty() {
            let mut words = text.split_whitespace();
            match words.next() {
                Some("/retry") => return self.on_command(Command::Retry),
                Some("/new") | Some("/reset") if self.cur.is_some() => return self.on_command(Command::NewSession),
                Some("/btw") => {
                    let question = text.trim_start_matches("/btw").trim().to_string();
                    if !question.is_empty() {
                        return self.ask_aside(question);
                    }
                }
                Some("/title") | Some("/rename") => {
                    let title = words.collect::<Vec<_>>().join(" ");
                    if let Some(id) = self.cur.as_ref().map(|c| c.stored_id.clone()).filter(|i| !i.is_empty()) {
                        if !title.is_empty() {
                            return self.on_command(Command::Rename { id, title });
                        }
                    }
                }
                _ => {}
            }
        }
        let shown = {
            let mut lines: Vec<String> = images.iter().map(|i| format!("[image: {}]", i.name)).collect();
            lines.extend(files.iter().map(|f| format!("[file: {}]", f.name)));
            if !text.is_empty() {
                lines.push(text.clone());
            }
            lines.join("\n")
        };
        let command = text.starts_with('/');
        self.outgoing = Some(Outgoing { text, images, attachments: Vec::new(), rewind: None, tries: 0, queued: false, files, refs: Vec::new() });
        if self.cur.is_none() {
            // A new chat exists on the gateway only from its first message.
            self.cur =
                Some(Current { profile: self.agent.clone(), loading: true, running: true, reasoning: self.draft_reasoning.clone(), ..Default::default() });
            self.transcript.clear();
            self.dirty.clear();
            self.transcript.push_user(&shown);
            self.emit(Update::Items(self.transcript.items.clone()));
            self.emit_view();
            let mut params = json!({"request_id": uuid_v4()});
            if !self.legacy {
                let source = ["gui", "tui"]
                    .into_iter()
                    .find(|s| self.create_sources.iter().any(|x| x.as_str() == *s))
                    .map(str::to_string)
                    .or_else(|| self.create_sources.first().cloned());
                if let Some(source) = source {
                    params["source"] = json!(source);
                }
                if self.create_params.iter().any(|p| p == "client") {
                    params["client"] = json!({"name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION")});
                }
            }
            if let Some(profile) = self.profile_for(None) {
                // RT-26 in the desktop: the picked profile always rides, `default` included.
                params["profile"] = json!(profile);
            }
            let allowed = |key: &str| self.legacy || self.create_params.iter().any(|p| p == key);
            if let Some((provider, model)) = self.draft_model.clone() {
                if allowed("model") {
                    params["model"] = json!(model);
                }
                if allowed("provider") && !provider.is_empty() {
                    params["provider"] = json!(provider);
                }
            }
            if !self.draft_reasoning.is_empty() && allowed("reasoning") {
                params["reasoning"] = json!(self.draft_reasoning);
            }
            if self.draft_fast && allowed("service_tier") {
                params["service_tier"] = json!("fast");
            }
            if !self.request("session.create", params, Pending::Create) {
                self.cur = None;
                self.outgoing = None;
                self.toast("Not connected to the gateway yet");
            }
            return;
        }
        // While a turn runs the gateway queues the prompt: it shows up when its turn starts.
        let busy = self.cur.as_ref().map(|c| c.running && !c.live_id.is_empty()).unwrap_or(false) && !command;
        if busy {
            if let Some(out) = self.outgoing.as_mut() {
                out.queued = true;
            }
            self.proceed();
            return;
        }
        let change = self.transcript.push_user(&shown);
        self.apply_changes(vec![change]);
        if let Some(cur) = self.cur.as_mut() {
            cur.running = true;
            cur.status.clear();
        }
        self.emit_view();
        self.proceed();
    }

    /// Replace the person's message at `index` and run from there.
    fn edit_message(&mut self, index: usize, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.ws.is_none() || self.phase != Phase::Online {
            self.toast("Not connected to the gateway yet");
            return;
        }
        if self.outgoing.is_some() {
            self.toast("The previous message is still being sent");
            return;
        }
        let Some(item) = self.transcript.items.get(index).filter(|i| i.kind == ItemKind::User) else {
            return;
        };
        let row_id = item.row_id;
        let Some(running) = self.cur.as_ref().filter(|c| !c.live_id.is_empty()).map(|c| c.running) else {
            self.toast("This conversation is still opening");
            return;
        };
        let (ordinal, after) = self.transcript.user_position(index);
        if row_id.is_none() && self.transcript.omitted > 0 {
            // The ordinal counts only what is loaded; without the row's own id the cut could land
            // on the wrong message.
            self.toast("Reopen this conversation to edit an earlier message");
            return;
        }
        self.outgoing = Some(Outgoing {
            text: text.clone(),
            images: Vec::new(),
            attachments: Vec::new(),
            rewind: Some(Rewind { row_id, ordinal, deep: after > 0 }),
            tries: 0,
            queued: false,
            files: Vec::new(),
            refs: Vec::new(),
        });
        self.transcript.truncate_at(index);
        self.transcript.push_user(&text);
        self.prompt = None;
        self.emit(Update::Prompt(None));
        self.dirty.clear();
        self.emit(Update::Items(self.transcript.items.clone()));
        if let Some(cur) = self.cur.as_mut() {
            cur.running = true;
            cur.status.clear();
        }
        self.emit_view();
        if running {
            // A rewind is never queued behind a running turn: stop it first.
            let live = self.cur.as_ref().map(|c| c.live_id.clone()).unwrap_or_default();
            let generation = self.cur.as_ref().map(|c| c.generation).unwrap_or(0);
            let mut params = json!({"session_id": live});
            if !self.legacy {
                params["execution_generation"] = json!(generation);
            }
            if let Some(profile) = self.profile_for(self.cur.as_ref()) {
                params["profile"] = json!(profile);
            }
            self.request("session.interrupt", params, Pending::InterruptThenSend);
        } else {
            self.proceed();
        }
    }

    /// Advance the waiting message: upload its next image, or send it.
    fn proceed(&mut self) {
        let Some(live) = self.cur.as_ref().map(|c| c.live_id.clone()).filter(|l| !l.is_empty()) else {
            return;
        };
        let Some(out) = self.outgoing.clone() else {
            return;
        };
        let profile = self.profile_for(self.cur.as_ref());
        if let Some(image) = out.images.first() {
            use base64::Engine as _;
            let mut params = json!({
                "session_id": live,
                "content_base64": base64::engine::general_purpose::STANDARD.encode(&image.bytes),
                "filename": image.name,
            });
            if let Some(profile) = &profile {
                params["profile"] = json!(profile);
            }
            self.request("image.attach_bytes", params, Pending::Attach);
            return;
        }
        if let Some(file) = out.files.first() {
            use base64::Engine as _;
            let data_url = format!("data:{};base64,{}", mime_for(&file.name), base64::engine::general_purpose::STANDARD.encode(&file.bytes));
            let mut params = json!({"session_id": live, "data_url": data_url, "name": file.name});
            if let Some(profile) = &profile {
                params["profile"] = json!(profile);
            }
            self.request("file.attach", params, Pending::AttachFile);
            return;
        }
        if out.text.starts_with('/') && out.attachments.is_empty() && out.refs.is_empty() && out.rewind.is_none() {
            let command = out.text.trim_start_matches('/').to_string();
            let mut params = json!({"session_id": live, "command": command});
            if let Some(profile) = &profile {
                params["profile"] = json!(profile);
            }
            self.request("slash.exec", params, Pending::Slash);
            return;
        }
        // Staged files ride as `@file:` refs ahead of the words, as the desktop sends them.
        let text = match (out.refs.is_empty(), out.text.is_empty()) {
            (true, _) => out.text.clone(),
            (false, true) => out.refs.join("\n"),
            (false, false) => format!("{}\n\n{}", out.refs.join("\n"), out.text),
        };
        let mut params = if self.legacy {
            json!({"session_id": live, "text": text, "submission_id": uuid_v4()})
        } else {
            json!({"session_id": live, "text": text, "input_id": uuid_v4()})
        };
        if !out.attachments.is_empty() {
            params["attachments"] = Value::Array(out.attachments.clone());
        }
        if let Some(rewind) = &out.rewind {
            match rewind.row_id {
                Some(row) => params["truncate_before_row_id"] = json!(row),
                None => params["truncate_before_user_ordinal"] = json!(rewind.ordinal),
            }
            params["confirm_truncate"] = json!(true);
            if rewind.ordinal == 0 && self.transcript.omitted == 0 {
                params["confirm_empty_truncate"] = json!(true);
            }
            if rewind.deep {
                params["confirm_deep_truncate"] = json!(true);
            }
        }
        if let Some(profile) = &profile {
            params["profile"] = json!(profile);
        }
        if !self.request("prompt.submit", params, Pending::Submit) {
            self.fail_outgoing("Not connected: the message was not sent");
        }
    }

    /// The waiting message could not go: say why and settle the turn.
    fn fail_outgoing(&mut self, message: &str) {
        // A prompt meant for the queue was never shown: the running turn goes on.
        if self.outgoing.take_if(|o| o.queued).is_some() {
            self.toast(format!("Not queued: {message}"));
            return;
        }
        self.outgoing = None;
        self.transcript.awaiting_start = false;
        let change = self.transcript.push_error(message);
        self.apply_changes(vec![change]);
        if let Some(cur) = self.cur.as_mut() {
            cur.running = false;
            cur.status.clear();
        }
        self.emit_view();
    }

    fn set_reasoning(&mut self, effort: String) {
        match self.cur.as_ref().filter(|c| !c.live_id.is_empty()) {
            None => {
                self.draft_reasoning = effort;
                self.emit_view();
            }
            Some(cur) => {
                let params = json!({
                    "session_id": cur.live_id,
                    "request_id": uuid_v4(),
                    "expected_revision": cur.revision,
                    "expected_generation": cur.generation,
                    "operation": "reasoning",
                    "payload": {"effort": effort},
                });
                self.request("session.mutate", params, Pending::SetReasoning(effort));
            }
        }
    }

    fn answer_prompt(&mut self, clarify: bool, answer: String) {
        let Some(prompt) = self.prompt.take() else { return };
        if prompt.clarify != clarify {
            self.prompt = Some(prompt);
            return;
        }
        self.emit(Update::Prompt(None));
        if let Some(id) = &prompt.request_id {
            let result = if clarify {
                let mut answers = serde_json::Map::new();
                answers.insert(prompt.prompt_id.clone(), json!(answer));
                json!({ "answers": answers })
            } else {
                json!({ "choice": answer })
            };
            self.send_raw(result_frame(id, result));
            return;
        }
        let Some(cur) = &self.cur else { return };
        let mut params = json!({"session_id": cur.live_id, "execution_generation": prompt.generation, "prompt_id": prompt.prompt_id});
        let method = if clarify {
            params["answer"] = json!(answer);
            "clarify.respond"
        } else {
            params["choice"] = json!(answer);
            if let Some(profile) = self.profile_for(self.cur.as_ref()) {
                params["profile"] = json!(profile);
            }
            "approval.respond"
        };
        self.request(method, params, Pending::Respond);
    }

    fn set_model(&mut self, provider: String, model: String) {
        match self.cur.as_ref().filter(|c| !c.live_id.is_empty()) {
            None => {
                self.draft_model = Some((provider, model));
                self.emit_view();
            }
            Some(cur) => {
                let mut payload = json!({"model": model});
                if !provider.is_empty() {
                    payload["provider"] = json!(provider);
                }
                let params = if self.legacy {
                    // Older servers switch models through the slash command.
                    let name = if provider.is_empty() { model.clone() } else { format!("{model} --provider {provider}") };
                    json!({"session_id": cur.live_id, "command": format!("/model {name}")})
                } else {
                    json!({
                        "session_id": cur.live_id,
                        "request_id": uuid_v4(),
                        "expected_revision": cur.revision,
                        "expected_generation": cur.generation,
                        "operation": "model",
                        "payload": payload,
                    })
                };
                let method = if self.legacy { "slash.exec" } else { "session.mutate" };
                self.request(method, params, Pending::SetModel { model, provider });
            }
        }
    }

    // ---- messages from tasks ----------------------------------------------------------------

    fn on_internal(&mut self, internal: Internal) {
        match internal {
            Internal::Probed(result) => self.emit(Update::Probe(result)),
            Internal::BrowserUrl(url) => self.emit(Update::OpenUrl(url)),
            Internal::SignedIn(result) => {
                self.sign_in = None;
                self.emit(Update::SignInBusy(false));
                match result {
                    Ok(saved) => {
                        self.drop_connection();
                        self.cur = None;
                        self.sessions.clear();
                        self.agents.clear();
                        self.agent.clear();
                        self.agent_chosen = false;
                        self.totals.clear();
                        self.rest_list = None;
                        self.avatars_asked.clear();
                        self.reset_conversation();
                        self.emit(Update::Sessions(Vec::new()));
                        self.emit(Update::Agents { agents: Vec::new(), selected: String::new() });
                        self.emit(Update::Connection { url: saved.url.clone(), user: saved.user.clone(), version: self.version.clone() });
                        self.store.set_connection(Some(saved));
                        self.attempt = 0;
                        self.set_phase(Phase::Connecting);
                        self.emit_view();
                        self.start_connection();
                    }
                    Err(message) => self.emit(Update::SignInError(message)),
                }
            }
            Internal::Tokens(gen, saved) => {
                // A refresh on a connection that has since been replaced still belongs to the same
                // sign-in unless the person signed out or in again meanwhile.
                let same_login = self.store.connection().map(|c| c.url == saved.url && c.mode == saved.mode && c.user == saved.user).unwrap_or(false);
                if gen <= self.gen && same_login {
                    self.store.set_connection(Some(saved));
                }
            }
            Internal::WsOpen(gen, sender) => {
                if gen != self.gen {
                    return;
                }
                self.ws = Some(sender);
                self.last_frame = Instant::now();
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                    let _ = tx.send(Msg::Int(Internal::HandshakeTimeout(gen)));
                });
            }
            Internal::HandshakeTimeout(gen) => {
                // A gateway that sent no ready frame still gets the handshake.
                if gen == self.gen {
                    self.begin_handshake(false);
                }
            }
            Internal::WsFrame(gen, text) => {
                if gen == self.gen {
                    self.last_frame = Instant::now();
                    self.on_frame(&text);
                }
            }
            Internal::WsClosed(gen, reason) => {
                if gen != self.gen || self.phase == Phase::SignedOut {
                    return;
                }
                self.ws = None;
                self.pending.clear();
                self.handshaken = false;
                let was_online = self.phase == Phase::Online;
                self.attempt += 1;
                if self.attempt == 1 && !was_online && !reason.is_empty() {
                    self.toast(reason);
                }
                self.set_phase(if was_online || self.attempt > 1 { Phase::Reconnecting } else { Phase::Connecting });
                let delay = Duration::from_secs(if was_online && self.attempt == 1 { 0 } else { (1u64 << self.attempt.min(4)).min(15) });
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let _ = tx.send(Msg::Int(Internal::Reconnect(gen)));
                });
            }
            Internal::Reconnect(gen) => {
                if gen == self.gen && self.ws.is_none() && self.phase != Phase::SignedOut {
                    self.start_connection();
                }
            }
            Internal::AuthExpired(gen, message) => {
                if gen != self.gen {
                    return;
                }
                self.drop_connection();
                self.store.set_connection(None);
                self.cur = None;
                self.sessions.clear();
                self.reset_conversation();
                self.emit(Update::Sessions(Vec::new()));
                self.set_phase(Phase::SignedOut);
                self.emit(Update::SignInError(message));
            }
            Internal::Listed { query, result } => {
                if query != self.query.trim() {
                    return; // the search moved on
                }
                match result {
                    Ok((rows, totals)) => {
                        self.rest_list = Some(true);
                        self.totals = totals;
                        self.adopt_rows(rows);
                    }
                    Err(_) => {
                        // An older gateway, or a sign-in REST does not take: list over the socket.
                        self.rest_list = Some(false);
                        self.request_list_ws();
                    }
                }
            }
            Internal::Resubmit(gen) => {
                if gen == self.gen && self.outgoing.is_some() {
                    self.proceed();
                }
            }
            Internal::ApiDone { call, result } => self.emit(Update::Api { call, result }),
            Internal::Fetched { path, download, result } => match result {
                Ok((mime, bytes)) => {
                    let name = crate::model::file_name(&path);
                    self.emit(Update::File { path, name, mime, bytes, download });
                }
                Err(message) => self.emit(Update::FileFailed { path, message, download }),
            },
            Internal::Rest { deleted, result } => match result {
                Ok(()) => {
                    if let Some((id, gone)) = deleted {
                        self.sessions.retain(|s| s.id != id);
                        self.emit_sessions();
                        if !gone {
                            self.toast("Archived");
                        } else if self.cur.as_ref().map(|c| c.stored_id == id).unwrap_or(false) {
                            self.cur = None;
                            self.reset_conversation();
                            self.emit_view();
                        }
                    }
                    self.request_list();
                }
                Err(message) => self.toast(message),
            },
        }
    }

    fn on_frame(&mut self, text: &str) {
        match parse_incoming(text) {
            Incoming::Response { id, result } => self.on_response(id, result),
            Incoming::Event { ty, session_id, generation, payload } => self.on_event(&ty, &session_id, generation, &payload),
            Incoming::ServerRequest { id, method, params } => match parse_request_prompt(&id, &method, &params) {
                Some(prompt) => {
                    self.prompt = Some(prompt.clone());
                    self.emit(Update::Prompt(Some(prompt)));
                }
                // Refuse what this client cannot answer, so the agent fails fast instead of
                // waiting out its timeout.
                None => {
                    self.send_raw(error_frame(&id, -32601, "not supported by this client"));
                }
            },
            Incoming::Unknown => {}
        }
    }

    fn on_event(&mut self, ty: &str, session_id: &str, generation: Option<i64>, payload: &Value) {
        match ty {
            "gateway.ready" => {
                let folded = payload.get("resumed_handshake").and_then(Value::as_bool).unwrap_or(false);
                self.begin_handshake(folded);
                return;
            }
            "sessions.changed" | "projects.changed" => {
                self.list_stale = true;
                return;
            }
            "session.title" => {
                let stored = payload.get("session_id").and_then(Value::as_str).unwrap_or(session_id).to_string();
                let title = payload.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if title.is_empty() {
                    return;
                }
                if let Some(row) = self.sessions.iter_mut().find(|s| s.id == stored) {
                    row.title = title.clone();
                    self.emit_sessions();
                } else {
                    self.list_stale = true;
                }
                if let Some(cur) = self.cur.as_mut().filter(|c| c.stored_id == stored || (!session_id.is_empty() && c.live_id == session_id)) {
                    cur.title = title;
                    self.emit_view();
                }
                return;
            }
            _ => {}
        }

        // Everything below belongs to the open conversation only.
        let (stored_id, known_generation) = match &self.cur {
            Some(cur) if !session_id.is_empty() && !cur.live_id.is_empty() && session_id == cur.live_id => {
                (cur.stored_id.clone(), cur.generation.max(generation.unwrap_or(0)))
            }
            _ => return,
        };
        match ty {
            "approval.request" | "clarify.request" => {
                let kind = if ty == "clarify.request" { "clarify" } else { "approval" };
                if let Some(prompt) = parse_prompt(kind, payload, known_generation) {
                    self.prompt = Some(prompt.clone());
                    self.emit(Update::Prompt(Some(prompt)));
                }
            }
            "approval.settled" | "clarify.settled" | "approval.cancelled" => {
                let id = payload.get("prompt_id").and_then(Value::as_str).unwrap_or("");
                if self.prompt.as_ref().map(|p| id.is_empty() || p.prompt_id == id).unwrap_or(false) {
                    self.prompt = None;
                    self.emit(Update::Prompt(None));
                }
            }
            "request.cancel" => {
                let id = payload.get("id").cloned().unwrap_or(Value::Null);
                if self.prompt.as_ref().map(|p| p.request_id.as_ref() == Some(&id)).unwrap_or(false) {
                    self.prompt = None;
                    self.emit(Update::Prompt(None));
                }
            }
            "todo.updated" => {
                self.take_todos(parse_todos(payload));
                return;
            }
            "session.usage" => {
                let usage = payload.get("usage").and_then(parse_usage).or_else(|| parse_usage(payload));
                if usage.is_some() && usage != self.usage {
                    self.usage = usage;
                    self.emit(Update::Usage(self.usage.clone()));
                }
                return;
            }
            "btw.complete" => {
                let answer = payload.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if !answer.is_empty() {
                    let question = payload.get("question").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let shown = if question.is_empty() { answer } else { format!("> {}\n\n{answer}", clip(&question, 200)) };
                    let change = self.transcript.push_output(&shown);
                    self.apply_changes(vec![change]);
                }
                return;
            }
            "tool.complete" if payload.get("todos").is_some() => self.take_todos(parse_todos(payload)),
            "session.info" => {
                if let Some(usage) = payload.get("usage").and_then(parse_usage) {
                    if Some(&usage) != self.usage.as_ref() {
                        self.usage = Some(usage);
                        self.emit(Update::Usage(self.usage.clone()));
                    }
                }
            }
            "message.start" if !self.queue.is_empty() => {
                // A queued prompt's turn begins: it leaves the queue for the transcript.
                let started = payload.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let at = self.queue.iter().position(|q| q.text.trim() == started || q.text.lines().last().map(str::trim) == Some(started.as_str()));
                if let Some(at) = at {
                    self.queue.remove(at);
                    self.emit(Update::Queue(self.queue.clone()));
                }
            }
            "session.replay_gap" => {
                // Frames were lost: take a fresh snapshot instead of guessing.
                if !stored_id.is_empty() {
                    self.request_resume(&stored_id);
                }
                return;
            }
            _ => {}
        }

        let mut view_changed = false;
        let mut settle = false;
        let mut list_stale = false;
        if let Some(cur) = self.cur.as_mut() {
            let before = (cur.running, cur.status.clone(), cur.model.clone(), cur.workspace.clone());
            cur.generation = known_generation;
            if let Some(revision) = payload.get("revision").and_then(Value::as_i64) {
                if matches!(ty, "session.info" | "session.updated") && revision > cur.revision {
                    cur.revision = revision;
                }
            }
            match ty {
                "message.start" | "message.delta" | "tool.start" | "reasoning.delta" | "thinking.delta" => {
                    cur.running = true;
                    if ty != "message.start" {
                        cur.status.clear();
                    }
                }
                "message.complete" => {
                    cur.running = false;
                    cur.status.clear();
                    list_stale = true;
                }
                "status.update" => {
                    let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("");
                    // Heartbeats only prove the turn is alive; they say nothing worth showing.
                    if kind != "heartbeat" {
                        cur.status = clip(payload.get("text").and_then(Value::as_str).unwrap_or("").trim(), 140);
                    }
                }
                "tool.generating" => {
                    let name = payload.get("name").and_then(Value::as_str).unwrap_or("tool");
                    cur.status = format!("Preparing {}…", name.replace('_', " "));
                }
                "session.info" => {
                    if let Some(model) = payload.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
                        cur.model = model.to_string();
                    }
                    if let Some(cwd) = payload.get("cwd").and_then(Value::as_str).filter(|c| !c.is_empty()) {
                        cur.workspace = workspace_label(cwd);
                        cur.cwd = cwd.to_string();
                    }
                    if let Some(fast) = payload.get("fast").and_then(Value::as_bool) {
                        cur.fast = fast;
                    }
                    if let Some(effort) = payload.get("reasoning_effort").and_then(Value::as_str) {
                        cur.reasoning = effort.to_string();
                    }
                    if let Some(running) = payload.get("running").and_then(Value::as_bool) {
                        if cur.running && !running {
                            settle = true;
                        }
                        cur.running = running;
                    }
                }
                _ => {}
            }
            let after = (cur.running, cur.status.clone(), cur.model.clone(), cur.workspace.clone());
            view_changed = before != after || ty == "session.info";
        }
        if list_stale {
            self.list_stale = true;
        }
        let mut changes = self.transcript.apply_event(ty, payload);
        if settle {
            changes.extend(self.transcript.settle());
        }
        self.apply_changes(changes);
        if view_changed {
            self.emit_view();
        }
        if ty == "message.complete" {
            // What a notification says when the person is not looking.
            let reply = self.transcript.items.iter().rev().find(|i| i.kind == ItemKind::Assistant).map(|i| i.text.clone()).unwrap_or_default();
            let failed = payload.get("status").and_then(Value::as_str) == Some("error");
            let text = if failed { "The turn failed".to_string() } else { clip(&crate::markdown::strip_inline(reply.trim()).replace('\n', " "), 180) };
            let title = self.cur.as_ref().map(|c| c.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| "Hermes".to_string());
            self.emit(Update::TurnFinished { title, text });
        }
    }

    fn on_response(&mut self, id: u64, result: Result<Value, RpcError>) {
        let Some(pending) = self.pending.remove(&id) else { return };
        match (pending, result) {
            (Pending::Hello, _) | (Pending::Quiet, _) => {}
            (Pending::Describe, Ok(v)) => {
                let list = |key: &str| -> Vec<String> {
                    v.get("session_create")
                        .and_then(|c| c.get(key))
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                        .unwrap_or_default()
                };
                self.create_sources = list("sources");
                self.create_params = list("parameters");
                self.legacy = false;
                self.after_describe();
            }
            (Pending::Describe, Err(_)) => {
                self.legacy = true;
                self.create_sources.clear();
                self.create_params.clear();
                self.after_describe();
            }
            (Pending::List, Ok(v)) => {
                let mut rows = parse_session_rows(&v);
                // The socket lists one agent: the one asked about.
                for row in rows.iter_mut().filter(|r| r.profile.is_empty()) {
                    row.profile = self.agent.clone();
                }
                self.adopt_rows(rows);
            }
            (Pending::Profiles, Ok(v)) => {
                self.agents = parse_profiles(&v);
                let saved = self.store.settings().agent.clone();
                let pick = if self.agents.iter().any(|a| a.name == self.agent) {
                    self.agent.clone()
                } else if self.agents.iter().any(|a| a.name == saved) {
                    self.agent_chosen = true;
                    saved
                } else {
                    self.agents.iter().find(|a| a.is_default).or(self.agents.first()).map(|a| a.name.clone()).unwrap_or_default()
                };
                self.agent = pick;
                self.emit_agents();
                for agent in self.agents.clone() {
                    if agent.has_avatar && self.avatars_asked.insert(agent.name.clone()) {
                        self.request("profiles.get_asset", json!({"name": agent.name, "asset": "avatar"}), Pending::Avatar(agent.name.clone()));
                    }
                }
                self.request_list();
                self.request_models();
            }
            (Pending::Profiles, Err(_)) => {
                // No agents list: one agent, the gateway's own.
                self.agents.clear();
                self.request_list();
                self.request_models();
            }
            (Pending::Avatar(profile), Ok(v)) => {
                if let Some(data) = v.get("data").and_then(Value::as_str).and_then(data_url_bytes) {
                    self.emit(Update::Avatar { profile, data });
                }
            }
            (Pending::Avatar(profile), Err(_)) => {
                self.avatars_asked.remove(&profile);
            }
            (Pending::List, Err(e)) => self.toast(format!("Could not load conversations: {}", e.message)),
            (Pending::Resume { stored_id }, Ok(v)) => {
                let snapshot = parse_snapshot(&v);
                if self.cur.as_ref().map(|c| c.stored_id == stored_id).unwrap_or(false) {
                    self.adopt_snapshot(snapshot, false);
                } else if !self.legacy && !snapshot.subscription_id.is_empty() {
                    // The person moved on while this one was opening.
                    let params = json!({"session_id": snapshot.session_id, "subscription_id": snapshot.subscription_id});
                    self.request("session.detach", params, Pending::Quiet);
                }
            }
            (Pending::Resume { stored_id }, Err(e)) => {
                if self.cur.as_ref().map(|c| c.stored_id == stored_id).unwrap_or(false) {
                    self.cur = None;
                    self.reset_conversation();
                    self.emit_view();
                    self.toast(format!("Could not open the conversation: {}", e.message));
                }
            }
            (Pending::Create, Ok(v)) => {
                let snapshot = parse_snapshot(&v);
                if snapshot.session_id.is_empty() {
                    self.outgoing = None;
                    self.fail_new_chat("The gateway did not start a conversation");
                    return;
                }
                self.adopt_snapshot(snapshot, true);
                self.draft_model = None;
                self.draft_reasoning.clear();
                self.list_stale = true;
                self.proceed();
            }
            (Pending::Create, Err(e)) => {
                self.outgoing = None;
                self.fail_new_chat(&e.message);
            }
            (Pending::Attach, Ok(v)) => {
                let attached = v.get("attached").and_then(Value::as_bool).unwrap_or(false);
                let path = v.get("path").and_then(Value::as_str).unwrap_or("").to_string();
                if !attached || path.is_empty() {
                    let message = v.get("message").and_then(Value::as_str).unwrap_or("The gateway did not accept the image").to_string();
                    self.fail_outgoing(&message);
                    return;
                }
                let mime = v.get("mime").and_then(Value::as_str).unwrap_or("image/jpeg").to_string();
                if let Some(out) = self.outgoing.as_mut() {
                    if !out.images.is_empty() {
                        out.images.remove(0);
                    }
                    out.attachments.push(json!({"path": path, "mime": mime}));
                }
                self.proceed();
            }
            (Pending::Attach, Err(e)) => self.fail_outgoing(&format!("Could not upload the image: {}", e.message)),
            (Pending::AttachFile, Ok(v)) => {
                let reference = v.get("ref_text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let path = v.get("path").and_then(Value::as_str).unwrap_or("").to_string();
                let reference = if !reference.is_empty() {
                    reference
                } else if !path.is_empty() {
                    format!("@file:{path}")
                } else {
                    self.fail_outgoing("The gateway did not accept the file");
                    return;
                };
                if let Some(out) = self.outgoing.as_mut() {
                    if !out.files.is_empty() {
                        out.files.remove(0);
                    }
                    out.refs.push(reference);
                }
                self.proceed();
            }
            (Pending::AttachFile, Err(e)) => self.fail_outgoing(&format!("Could not upload the file: {}", e.message)),
            (Pending::Submit, Ok(v)) => {
                // A rewrite renumbers the surviving messages: keep their ids for the next rewind.
                if let Some(ids) = v.get("survivor_user_row_ids").and_then(Value::as_array) {
                    let ids: Vec<Option<i64>> = ids.iter().map(Value::as_i64).collect();
                    self.transcript.rebind_row_ids(&ids, 1);
                }
                let out = self.outgoing.take();
                let admission = v.get("admission_id").and_then(Value::as_str).unwrap_or("").to_string();
                let waiting = v.get("status").and_then(Value::as_str) == Some("queued");
                if let Some(out) = out.filter(|o| o.queued) {
                    if waiting && !admission.is_empty() && !self.queue.iter().any(|q| q.admission_id == admission) {
                        let mut shown: Vec<String> = out.images.iter().map(|i| format!("[image: {}]", i.name)).collect();
                        if !out.text.is_empty() {
                            shown.push(out.text.clone());
                        }
                        self.queue.push(Queued { admission_id: admission, text: shown.join("\n"), steering: false });
                        self.emit(Update::Queue(self.queue.clone()));
                    }
                }
            }
            (Pending::Steer(admission_id), Ok(_)) => {
                if let Some(at) = self.queue.iter().position(|q| q.admission_id == admission_id) {
                    let queued = self.queue.remove(at);
                    let change = self.transcript.push_notice(&format!("↪ {}", clip(queued.text.trim(), 300)));
                    self.apply_changes(vec![change]);
                    self.emit(Update::Queue(self.queue.clone()));
                }
            }
            (Pending::Steer(_), Err(e)) => {
                let message = match e.message.as_str() {
                    "session_idle" => "The turn already finished: the message runs next".to_string(),
                    "steer_unavailable" => "The running turn cannot take it now; it stays queued".to_string(),
                    "admission_started" => "That message has already started".to_string(),
                    other => format!("Could not steer: {other}"),
                };
                self.toast(message);
            }
            (Pending::CancelQueued { admission_id, edit }, result) => {
                if let Err(e) = &result {
                    if e.message != "not_found" {
                        self.toast(format!("Could not take the message back: {}", e.message));
                        return;
                    }
                }
                if let Some(at) = self.queue.iter().position(|q| q.admission_id == admission_id) {
                    let queued = self.queue.remove(at);
                    self.emit(Update::Queue(self.queue.clone()));
                    if edit {
                        let text = queued.text.lines().filter(|l| !l.starts_with("[image: ")).collect::<Vec<_>>().join("\n");
                        self.emit(Update::Prefill(text));
                    }
                }
            }
            (Pending::Btw(question), Ok(_)) => {
                let change = self.transcript.push_notice(&format!("btw: {}", clip(&question, 300)));
                self.apply_changes(vec![change]);
            }
            (Pending::Btw(_), Err(e)) => self.toast(format!("Could not ask: {}", e.message)),
            (Pending::Submit, Err(e)) => {
                // 4009: the session is still busy (an edit raced the stop): try again shortly.
                let retry = e.code == 4009 && self.outgoing.as_ref().map(|o| o.tries < 4).unwrap_or(false);
                if retry {
                    if let Some(out) = self.outgoing.as_mut() {
                        out.tries += 1;
                    }
                    let (tx, gen) = (self.tx.clone(), self.gen);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        let _ = tx.send(Msg::Int(Internal::Resubmit(gen)));
                    });
                } else {
                    self.fail_outgoing(&e.message);
                }
            }
            (Pending::Slash, Ok(v)) => {
                self.outgoing = None;
                self.transcript.awaiting_start = false;
                let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
                let kind = field("type");
                let message = field("message");
                if kind == "send" && !message.is_empty() {
                    // The command expands into a prompt: send that.
                    self.outgoing = Some(Outgoing {
                        text: message,
                        images: Vec::new(),
                        attachments: Vec::new(),
                        rewind: None,
                        tries: 0,
                        queued: false,
                        files: Vec::new(),
                        refs: Vec::new(),
                    });
                    self.proceed();
                    return;
                }
                if kind == "prefill" && !message.is_empty() {
                    self.emit(Update::Prefill(message));
                }
                let mut changes = Vec::new();
                let output = field("output");
                if !output.is_empty() {
                    changes.push(self.transcript.push_output(&format!("```\n{output}\n```")));
                }
                for key in ["notice", "warning"] {
                    let line = field(key);
                    if !line.is_empty() {
                        changes.push(self.transcript.push_notice(&line));
                    }
                }
                if changes.is_empty() && kind != "prefill" {
                    changes.push(self.transcript.push_notice("Done"));
                }
                self.apply_changes(changes);
                if let Some(cur) = self.cur.as_mut() {
                    cur.running = false;
                }
                self.list_stale = true;
                self.emit_view();
            }
            (Pending::Slash, Err(e)) => self.fail_outgoing(&e.message),
            (Pending::Complete(text), Ok(v)) => {
                if text == self.completing {
                    let (items, replace_from) = parse_completions(&v);
                    self.emit(Update::Completions { text, items, replace_from });
                }
            }
            (Pending::Complete(_), Err(_)) => {}
            (Pending::SetReasoning(effort), Ok(v)) => {
                if let Some(cur) = self.cur.as_mut() {
                    if let Some(revision) = v.get("revision").and_then(Value::as_i64) {
                        cur.revision = cur.revision.max(revision);
                    }
                    cur.reasoning = v.get("effort").and_then(Value::as_str).unwrap_or(&effort).to_string();
                }
                self.emit_view();
            }
            (Pending::SetReasoning(_), Err(e)) => self.toast(format!("Could not change the reasoning level: {}", e.message)),
            (Pending::InterruptThenSend, _) => self.proceed(),
            (Pending::Interrupt, Ok(_)) | (Pending::Respond, Ok(_)) => {}
            (Pending::Interrupt, Err(e)) => self.toast(format!("Could not stop the turn: {}", e.message)),
            (Pending::Respond, Err(e)) => self.toast(format!("The answer was not accepted: {}", e.message)),
            (Pending::Models, Ok(v)) => {
                let (providers, model, provider) = parse_model_options(&v);
                if self.default_model != model {
                    self.default_model = model.clone();
                    if self.cur.is_none() {
                        self.emit_view();
                    }
                }
                self.emit(Update::Models { providers, model, provider });
            }
            (Pending::Models, Err(_)) => {}
            (Pending::SetModel { model, provider: _ }, Ok(v)) => {
                let status = v.get("status").and_then(Value::as_str).unwrap_or("");
                if status == "confirmation_required" {
                    let message = v.get("message").and_then(Value::as_str).unwrap_or("This model needs a confirmation the mobile app cannot give yet");
                    self.toast(message);
                    return;
                }
                if let Some(cur) = self.cur.as_mut() {
                    if let Some(revision) = v.get("revision").and_then(Value::as_i64) {
                        cur.revision = cur.revision.max(revision);
                    }
                    cur.model = v.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()).unwrap_or(&model).to_string();
                }
                if status == "deferred" {
                    self.toast("The model changes after the current turn");
                }
                self.emit_view();
            }
            (Pending::SetModel { .. }, Err(e)) => self.toast(format!("Could not switch model: {}", e.message)),
        }
    }

    fn adopt_rows(&mut self, mut rows: Vec<SessionRow>) {
        // Pinned first; the gateway's own order (most recent first) otherwise.
        rows.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_active.partial_cmp(&a.last_active).unwrap_or(std::cmp::Ordering::Equal)));
        self.sessions = rows;
        if !self.agent_chosen && !self.agents.is_empty() && self.query.trim().is_empty() {
            // Nothing picked yet and the default agent is idle: open on the agent with the most
            // recent conversation, the one the person is using.
            let has_own = self.sessions.iter().any(|s| s.profile == self.agent);
            let latest = self
                .sessions
                .iter()
                .filter(|s| !s.profile.is_empty())
                .max_by(|a, b| a.last_active.partial_cmp(&b.last_active).unwrap_or(std::cmp::Ordering::Equal));
            if let Some(latest) = latest {
                if !has_own && latest.profile != self.agent && self.agents.iter().any(|a| a.name == latest.profile) {
                    let name = latest.profile.clone();
                    self.set_agent(name, false);
                }
            }
        }
        self.emit_agents();
        self.emit_sessions();
        // A conversation opened before its row arrived takes its title from the list.
        let mut retitled = false;
        if let Some(cur) = self.cur.as_mut().filter(|c| c.title.is_empty() && !c.stored_id.is_empty()) {
            if let Some(row) = self.sessions.iter().find(|s| s.id == cur.stored_id && !s.title.is_empty()) {
                cur.title = row.title.clone();
                retitled = true;
            }
        }
        if retitled {
            self.emit_view();
        }
    }

    fn fail_new_chat(&mut self, message: &str) {
        self.transcript.awaiting_start = false;
        self.cur = None;
        let change = self.transcript.push_error(message);
        self.apply_changes(vec![change]);
        self.emit_view();
    }

    /// Make a `session.create` / `session.resume` answer the open conversation. `keep_transcript`
    /// leaves the rows already shown (a new chat's first prompt) instead of loading history.
    fn adopt_snapshot(&mut self, snapshot: Snapshot, keep_transcript: bool) {
        let previous_title = self.cur.as_ref().map(|c| c.title.clone()).unwrap_or_default();
        let listed_title = self.sessions.iter().find(|s| s.id == snapshot.stored_id).map(|s| s.title.clone()).unwrap_or_default();
        let title = [listed_title, snapshot.title.clone(), previous_title].into_iter().find(|t| !t.trim().is_empty()).unwrap_or_default();
        let profile = self.cur.as_ref().map(|c| c.profile.clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| self.agent.clone());
        self.cur = Some(Current {
            profile,
            stored_id: snapshot.stored_id.clone(),
            live_id: snapshot.session_id.clone(),
            subscription: snapshot.subscription_id.clone(),
            title,
            model: if snapshot.model.is_empty() { self.default_model.clone() } else { snapshot.model.clone() },
            workspace: workspace_label(&snapshot.cwd),
            cwd: snapshot.cwd.clone(),
            fast: snapshot.fast,
            running: snapshot.running,
            loading: false,
            status: String::new(),
            generation: snapshot.generation,
            revision: snapshot.revision,
            reasoning: snapshot.reasoning.clone(),
        });
        if !keep_transcript {
            self.transcript.load_history(&snapshot.rows);
            if !snapshot.inflight_user.trim().is_empty() {
                self.transcript.push_user(&snapshot.inflight_user);
                self.transcript.awaiting_start = false;
            }
            if !snapshot.inflight_assistant.is_empty() {
                self.transcript.apply_event("message.delta", &json!({"text": snapshot.inflight_assistant}));
            }
            self.dirty.clear();
            self.emit(Update::Items(self.transcript.items.clone()));
            self.prompt = snapshot.prompts.first().cloned();
            self.emit(Update::Prompt(self.prompt.clone()));
        }
        self.set_side_state(snapshot.todos, snapshot.queued, snapshot.usage);
        self.emit_view();
    }
}

// ---- tasks --------------------------------------------------------------------------------------

/// Renew the access token when it is about to expire, reporting the new pair to the actor.
async fn ensure_fresh(http: &reqwest::Client, saved: &mut Saved, tx: &UnboundedSender<Msg>, gen: u64, force: bool) -> Result<(), AuthError> {
    if saved.mode != AuthMode::Bearer || saved.refresh_token.is_empty() {
        return Ok(());
    }
    if !force && !auth::needs_refresh(saved.expires_at) {
        return Ok(());
    }
    match auth::refresh(http, &saved.url, &saved.refresh_token, &saved.provider).await {
        Ok(tokens) => {
            saved.access_token = tokens.access_token;
            saved.refresh_token = tokens.refresh_token;
            saved.expires_at = tokens.expires_at;
            let _ = tx.send(Msg::Int(Internal::Tokens(gen, saved.clone())));
            Ok(())
        }
        // An unreachable identity provider is no verdict on the token: use it while it lasts.
        Err(AuthError::Unavailable(_)) if !force => Ok(()),
        Err(e) => Err(e),
    }
}

async fn socket_url(http: &reqwest::Client, saved: &mut Saved, tx: &UnboundedSender<Msg>, gen: u64) -> Result<String, AuthError> {
    match saved.mode {
        AuthMode::None => Ok(ws_url(&saved.url, None)),
        AuthMode::Token => Ok(ws_url(&saved.url, Some(("token", saved.session_token.as_str())))),
        AuthMode::Bearer => {
            ensure_fresh(http, saved, tx, gen, false).await?;
            let ticket = match auth::ws_ticket(http, &saved.url, &saved.access_token).await {
                Ok(ticket) => ticket,
                Err(AuthError::Expired(message)) => {
                    if saved.refresh_token.is_empty() {
                        return Err(AuthError::Expired(message));
                    }
                    // The gate does not renew a native bearer itself: one forced refresh, then retry.
                    ensure_fresh(http, saved, tx, gen, true).await?;
                    auth::ws_ticket(http, &saved.url, &saved.access_token).await?
                }
                Err(e) => return Err(e),
            };
            Ok(ws_url(&saved.url, Some(("ticket", ticket.as_str()))))
        }
    }
}

async fn run_connection(gen: u64, mut saved: Saved, http: reqwest::Client, tx: UnboundedSender<Msg>) {
    let send = |internal: Internal| {
        let _ = tx.send(Msg::Int(internal));
    };
    let url = match socket_url(&http, &mut saved, &tx, gen).await {
        Ok(url) => url,
        Err(AuthError::Expired(message)) => return send(Internal::AuthExpired(gen, message)),
        Err(AuthError::Unavailable(message)) => return send(Internal::WsClosed(gen, message)),
    };
    let host = crate::util::host_label(&saved.url);
    let stream = match tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(url.as_str())).await {
        Err(_) => return send(Internal::WsClosed(gen, format!("{host} did not answer in time"))),
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response))) => {
            let status = response.status().as_u16();
            if (status == 401 || status == 403) && saved.mode == AuthMode::Token {
                // The upgrade names no reason; ask the REST side whether the token is still good.
                if let Err(AuthError::Expired(message)) = auth::who_am_i(&http, &saved.url, &saved.session_token).await {
                    return send(Internal::AuthExpired(gen, message));
                }
            }
            return send(Internal::WsClosed(gen, format!("{host} refused the live connection (HTTP {status})")));
        }
        Ok(Err(e)) => return send(Internal::WsClosed(gen, format!("Could not connect to {host}: {e}"))),
        Ok(Ok((stream, _response))) => stream,
    };
    let (mut sink, mut source) = stream.split();
    let (out_tx, mut out_rx) = unbounded_channel::<String>();
    send(Internal::WsOpen(gen, out_tx));
    let mut reason = String::new();
    let mut auth_closed = false;
    loop {
        tokio::select! {
            incoming = source.next() => match incoming {
                Some(Ok(Message::Text(text))) => send(Internal::WsFrame(gen, text.to_string())),
                Some(Ok(Message::Binary(bytes))) => {
                    if let Ok(text) = std::str::from_utf8(&bytes) {
                        send(Internal::WsFrame(gen, text.to_string()));
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    if let Some(frame) = frame {
                        let code = u16::from(frame.code);
                        auth_closed = code == 4401;
                        reason = format!("The gateway closed the connection ({code} {})", frame.reason);
                    }
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    reason = format!("Connection lost: {e}");
                    break;
                }
                None => break,
            },
            outgoing = out_rx.recv() => match outgoing {
                Some(frame) => {
                    if sink.send(Message::Text(frame.into())).await.is_err() {
                        break;
                    }
                }
                // The actor dropped this connection.
                None => {
                    let _ = sink.close().await;
                    break;
                }
            },
        }
    }
    if auth_closed {
        send(Internal::AuthExpired(gen, "The gateway no longer accepts this sign-in".into()));
    } else {
        send(Internal::WsClosed(gen, reason.trim().to_string()));
    }
}

/// Every agent's conversations in one read (`GET /api/profiles/sessions`), as the desktop's
/// sidebar loads them, with each agent's total.
async fn list_all_profiles(
    http: &reqwest::Client,
    mut saved: Saved,
    query: &str,
    tx: &UnboundedSender<Msg>,
    gen: u64,
) -> Result<(Vec<SessionRow>, HashMap<String, i64>), String> {
    ensure_fresh(http, &mut saved, tx, gen, false).await.map_err(|e| e.message().to_string())?;
    let mut url = format!("{}/api/profiles/sessions?limit=200&offset=0&order=recent&archived=exclude&exclude_sources=cron", saved.url);
    if !query.is_empty() {
        url.push_str(&format!("&search={}", encode_component(query)));
    }
    let mut request = http.get(url);
    if let Some(bearer) = saved.bearer() {
        request = request.bearer_auth(bearer);
        if saved.mode == AuthMode::Token {
            request = request.header("X-Hermes-Session-Token", bearer);
        }
    }
    let resp = request.send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    let totals = v
        .get("profile_totals")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, n)| n.as_i64().map(|n| (k.clone(), n))).collect())
        .unwrap_or_default();
    Ok((parse_session_rows(&v), totals))
}

/// The type a staged file's data URL names, from its extension.
fn mime_for(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("txt" | "log") => "text/plain",
        Some("csv") => "text/csv",
        Some("json") => "application/json",
        Some("pdf") => "application/pdf",
        Some("html" | "htm") => "text/html",
        Some("xml") => "application/xml",
        Some("yaml" | "yml") => "application/yaml",
        Some("zip") => "application/zip",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("py" | "rs" | "js" | "ts" | "go" | "java" | "c" | "cpp" | "h" | "sh" | "toml" | "ini") => "text/plain",
        _ => "application/octet-stream",
    }
}

/// One [`Api`] call over HTTP.
async fn api_request(
    http: &reqwest::Client,
    mut saved: Saved,
    call: &Api,
    profile: Option<String>,
    tx: &UnboundedSender<Msg>,
    gen: u64,
) -> Result<Value, String> {
    ensure_fresh(http, &mut saved, tx, gen, false).await.map_err(|e| e.message().to_string())?;
    let (method, path, body) = crate::api::route(call, profile.as_deref());
    let url = format!("{}{path}", saved.url);
    let mut request = match method {
        crate::api::Method::Get => http.get(url),
        crate::api::Method::Post => http.post(url),
        crate::api::Method::Put => http.put(url),
        crate::api::Method::Delete => http.delete(url),
    };
    if let Some(body) = body {
        request = request.json(&body);
    }
    match saved.bearer() {
        Some(bearer) if saved.mode == AuthMode::Token => request = request.bearer_auth(bearer).header("X-Hermes-Session-Token", bearer),
        Some(bearer) => request = request.bearer_auth(bearer),
        None => {}
    }
    let resp = request.send().await.map_err(|e| format!("Could not reach the gateway: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(crate::api::refusal(status.as_u16(), &text));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The most a file read for the phone may weigh.
const FETCH_MAX: usize = 32 * 1024 * 1024;

/// `GET /api/files/download`: a file on the gateway's machine, with its type.
async fn fetch_remote_file(
    http: &reqwest::Client,
    mut saved: Saved,
    path: &str,
    profile: Option<String>,
    tx: &UnboundedSender<Msg>,
    gen: u64,
) -> Result<(String, Vec<u8>), String> {
    ensure_fresh(http, &mut saved, tx, gen, false).await.map_err(|e| e.message().to_string())?;
    let path = path.strip_prefix("file://").unwrap_or(path);
    let mut url = format!("{}/api/files/download?path={}", saved.url, encode_component(path));
    if let Some(profile) = &profile {
        url.push_str(&format!("&profile={}", encode_component(profile)));
    }
    let mut request = http.get(url);
    match saved.bearer() {
        Some(bearer) if saved.mode == AuthMode::Token => request = request.bearer_auth(bearer).header("X-Hermes-Session-Token", bearer),
        Some(bearer) => request = request.bearer_auth(bearer),
        None => {}
    }
    let resp = request.send().await.map_err(|e| format!("Could not reach the gateway: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("detail").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| status.to_string());
        return Err(format!("Could not open the file: {detail}"));
    }
    if resp.content_length().is_some_and(|n| n as usize > FETCH_MAX) {
        return Err("The file is too large to open on the phone".into());
    }
    let mime = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream").to_string();
    let bytes = resp.bytes().await.map_err(|e| format!("The download broke off: {e}"))?;
    if bytes.len() > FETCH_MAX {
        return Err("The file is too large to open on the phone".into());
    }
    Ok((mime.split(';').next().unwrap_or("").trim().to_string(), bytes.to_vec()))
}

async fn rest_mutation(
    http: &reqwest::Client,
    mut saved: Saved,
    op: RestOp,
    profile: Option<String>,
    tx: &UnboundedSender<Msg>,
    gen: u64,
) -> Result<(), String> {
    ensure_fresh(http, &mut saved, tx, gen, false).await.map_err(|e| e.message().to_string())?;
    let authed = |req: reqwest::RequestBuilder| match saved.bearer() {
        Some(bearer) if saved.mode == AuthMode::Token => req.bearer_auth(bearer).header("X-Hermes-Session-Token", bearer),
        Some(bearer) => req.bearer_auth(bearer),
        None => req,
    };
    // Each agent keeps its own conversations: name the one this belongs to.
    let scope = profile.as_deref().map(|p| format!("profile={}", encode_component(p)));
    let id = match &op {
        RestOp::Rename { id, .. } | RestOp::Flag { id, .. } | RestOp::Delete { id } => id.clone(),
    };
    let base = format!("{}/api/sessions/{}", saved.url, encode_component(&id));
    // The owner fences edits by revision; read the current one first.
    let snapshot_url = match &scope {
        Some(scope) => format!("{base}/mutation-snapshot?{scope}"),
        None => format!("{base}/mutation-snapshot"),
    };
    let snapshot: Value = match authed(http.get(snapshot_url)).send().await {
        Ok(resp) if resp.status().is_success() => resp.json().await.unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let revision = snapshot.get("runtime_revision").and_then(Value::as_i64);
    let generation = snapshot.get("runtime_generation").and_then(Value::as_i64);
    let request_id = uuid_v4();
    let request = match &op {
        RestOp::Delete { .. } => {
            let mut url = format!("{base}?request_id={request_id}");
            if let Some(r) = revision {
                url.push_str(&format!("&expected_revision={r}"));
            }
            if let Some(g) = generation {
                url.push_str(&format!("&expected_generation={g}"));
            }
            if let Some(scope) = &scope {
                url.push_str(&format!("&{scope}"));
            }
            http.delete(url)
        }
        RestOp::Rename { title, .. } => {
            let mut body = json!({"title": title, "request_id": request_id});
            if let Some(profile) = &profile {
                body["profile"] = json!(profile);
            }
            if let Some(r) = revision {
                body["expected_revision"] = json!(r);
            }
            if let Some(g) = generation {
                body["expected_generation"] = json!(g);
            }
            http.patch(base.as_str()).json(&body)
        }
        RestOp::Flag { key, value, .. } => {
            let mut body = json!({"request_id": request_id});
            body[*key] = json!(value);
            if let Some(profile) = &profile {
                body["profile"] = json!(profile);
            }
            if let Some(r) = revision {
                body["expected_revision"] = json!(r);
            }
            if let Some(g) = generation {
                body["expected_generation"] = json!(g);
            }
            http.patch(base.as_str()).json(&body)
        }
    };
    let resp = authed(request).send().await.map_err(|e| format!("Could not reach the gateway: {e}"))?;
    if resp.status().is_success() {
        return Ok(());
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.get("detail").map(|d| d.as_str().map(str::to_string).unwrap_or_else(|| d.to_string())))
        .unwrap_or_else(|| status.to_string());
    Err(format!("The gateway refused the change: {detail}"))
}
