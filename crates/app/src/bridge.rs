//! Engine updates → interface state. Everything here runs on the UI thread.

mod compose;
mod files;
mod pages;
mod status;

use crate::transcript::{self, Cache, Context};
use crate::{
    platform, AgentEntry, App, AppWindow, AttachmentEntry, ChoiceEntry, CompletionEntry, EffortEntry, FsEntry, ModelEntry, ProviderEntry, QueueEntry, Row,
    SessionEntry, SkillEntry, Theme, TodoEntry, Tr,
};
use hermes_core::protocol::{model_label, Agent, Completion};
use hermes_core::util::{age_label, host_label, now_secs};
use hermes_core::{Command, Engine, Item, ItemKind, Phase, Prompt, ProviderModels, SessionRow, Update};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

/// An avatar as the interface draws it, at most 256px on a side.
pub fn decode_image(bytes: &[u8]) -> Option<slint::Image> {
    let decoded = image::load_from_memory(bytes).ok()?.thumbnail(256, 256).to_rgba8();
    let (w, h) = decoded.dimensions();
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(decoded.as_raw(), w, h);
    Some(slint::Image::from_rgba8(buffer))
}

/// A picture shown inline in the conversation.
pub enum Media {
    Loading,
    Ready(slint::Image),
    Failed,
}

/// A picture as a preview shows it, at most 2048px on a side.
pub fn decode_full_image(bytes: &[u8]) -> Option<slint::Image> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let decoded = if decoded.width() > 2048 || decoded.height() > 2048 { decoded.thumbnail(2048, 2048) } else { decoded };
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h);
    Some(slint::Image::from_rgba8(buffer))
}

/// How many launch artworks ship (`ui/app.slint` maps the index to an image).
pub const ARTWORKS: u32 = 5;

fn choice_label(id: &str, zh: bool) -> (String, i32) {
    let label = match (id, zh) {
        ("once", false) => "Allow once",
        ("once", true) => "允許一次",
        ("session", false) => "Allow for this session",
        ("session", true) => "本次對話皆允許",
        ("always", false) => "Always allow",
        ("always", true) => "一律允許",
        ("deny", false) => "Deny",
        ("deny", true) => "拒絕",
        (other, _) => other,
    };
    let tone = match id {
        "once" => 0,
        "deny" => 2,
        _ => 1,
    };
    (label.to_string(), tone)
}

pub struct Ui {
    window: slint::Weak<AppWindow>,
    engine: Option<Engine>,
    rows: Rc<VecModel<Row>>,
    /// The stamp of each row the interface holds (see `transcript::Rendered`).
    stamps: Vec<u64>,
    items: Vec<Item>,
    /// Bumped for an item whenever it changes.
    revs: Vec<u64>,
    next_rev: u64,
    cache: Cache,
    /// Open tool calls, reasoning blocks and work groups, by row key.
    expanded: HashSet<String>,
    running: bool,
    status: String,
    agents: Vec<Agent>,
    agent: String,
    avatars: HashMap<String, slint::Image>,
    agent_rows: Rc<VecModel<AgentEntry>>,
    pinned: Rc<VecModel<SessionEntry>>,
    sessions: Rc<VecModel<SessionEntry>>,
    models: Rc<VecModel<ModelEntry>>,
    providers: Rc<VecModel<ProviderEntry>>,
    choices: Rc<VecModel<ChoiceEntry>>,
    listed: Vec<SessionRow>,
    prompt: Option<Prompt>,
    session_id: String,
    artwork_chosen: bool,
    toast_timer: slint::Timer,
    scroll_soon: slint::Timer,
    scroll_later: slint::Timer,
    // ---- composing (see `compose.rs`) ----
    attachments: Rc<VecModel<AttachmentEntry>>,
    completions: Rc<VecModel<CompletionEntry>>,
    efforts: Rc<VecModel<EffortEntry>>,
    /// Files waiting to go with the next message.
    attached: Vec<compose::Attached>,
    next_attachment: u64,
    picker_timer: slint::Timer,
    /// Pictures the conversation shows inline, by path (or by name, for one just sent).
    media: HashMap<String, Media>,
    fast: bool,
    /// The level thinking goes back to when switched on again.
    last_effort: String,
    completion_items: Vec<Completion>,
    completion_from: usize,
    complete_timer: slint::Timer,
    /// The transcript index of the message being edited.
    editing: Option<usize>,
    model_providers: Vec<ProviderModels>,
    /// The model and provider the gateway named current, and what the picker is filtered by.
    model_current: (String, String),
    model_filter: String,
    model: String,
    reasoning: String,
    asked_notifications: bool,
    models_asked_for: String,
    // ---- around the conversation (see `status.rs`) ----
    todos: Rc<VecModel<TodoEntry>>,
    queue: Rc<VecModel<QueueEntry>>,
    /// The file the open preview waits for.
    previewing: String,
    // ---- the agent's pages and the right panel (see `pages.rs`) ----
    skills: Rc<VecModel<SkillEntry>>,
    skills_list: Vec<pages::Skill>,
    fs_entries: Rc<VecModel<FsEntry>>,
    fs_path: String,
    fs_root: String,
    /// The open conversation's working folder.
    cwd: String,
    editor_target: pages::EditorTarget,
    // ---- the phone's own files in the attach picker ----
}

impl Ui {
    pub fn new(window: &AppWindow, engine: Option<Engine>) -> Self {
        let ui = Ui {
            window: window.as_weak(),
            engine,
            rows: Rc::new(VecModel::default()),
            stamps: Vec::new(),
            items: Vec::new(),
            revs: Vec::new(),
            next_rev: 0,
            cache: Cache::default(),
            expanded: HashSet::new(),
            running: false,
            status: String::new(),
            agents: Vec::new(),
            agent: String::new(),
            avatars: HashMap::new(),
            agent_rows: Rc::new(VecModel::default()),
            pinned: Rc::new(VecModel::default()),
            sessions: Rc::new(VecModel::default()),
            models: Rc::new(VecModel::default()),
            providers: Rc::new(VecModel::default()),
            choices: Rc::new(VecModel::default()),
            listed: Vec::new(),
            prompt: None,
            session_id: String::new(),
            artwork_chosen: false,
            toast_timer: slint::Timer::default(),
            scroll_soon: slint::Timer::default(),
            scroll_later: slint::Timer::default(),
            attachments: Rc::new(VecModel::default()),
            completions: Rc::new(VecModel::default()),
            efforts: Rc::new(VecModel::default()),
            attached: Vec::new(),
            next_attachment: 0,
            picker_timer: slint::Timer::default(),
            media: HashMap::new(),
            fast: false,
            last_effort: String::new(),
            completion_items: Vec::new(),
            completion_from: 0,
            complete_timer: slint::Timer::default(),
            editing: None,
            model_providers: Vec::new(),
            model_current: (String::new(), String::new()),
            model_filter: String::new(),
            model: String::new(),
            reasoning: String::new(),
            asked_notifications: false,
            models_asked_for: String::new(),
            todos: Rc::new(VecModel::default()),
            queue: Rc::new(VecModel::default()),
            previewing: String::new(),
            skills: Rc::new(VecModel::default()),
            skills_list: Vec::new(),
            fs_entries: Rc::new(VecModel::default()),
            fs_path: String::new(),
            fs_root: String::new(),
            cwd: String::new(),
            editor_target: pages::EditorTarget::None,
        };
        let app = window.global::<App>();
        app.set_rows(ModelRc::from(ui.rows.clone()));
        app.set_pinned(ModelRc::from(ui.pinned.clone()));
        app.set_sessions(ModelRc::from(ui.sessions.clone()));
        app.set_models(ModelRc::from(ui.models.clone()));
        app.set_agents(ModelRc::from(ui.agent_rows.clone()));
        app.set_providers(ModelRc::from(ui.providers.clone()));
        app.set_prompt_choices(ModelRc::from(ui.choices.clone()));
        app.set_attachments(ModelRc::from(ui.attachments.clone()));
        app.set_completions(ModelRc::from(ui.completions.clone()));
        app.set_efforts(ModelRc::from(ui.efforts.clone()));
        app.set_todos(ModelRc::from(ui.todos.clone()));
        app.set_queue(ModelRc::from(ui.queue.clone()));
        app.set_skills(ModelRc::from(ui.skills.clone()));
        app.set_fs_entries(ModelRc::from(ui.fs_entries.clone()));
        app.set_app_version(env!("CARGO_PKG_VERSION").into());
        ui
    }

    pub fn set_engine(&mut self, engine: Engine) {
        self.engine = Some(engine);
    }

    fn zh(&self) -> bool {
        self.window.upgrade().map(|w| w.global::<Tr>().get_zh()).unwrap_or(false)
    }

    /// Follow the newest message, once layout has caught up with the new rows.
    pub fn follow(&self, force: bool) {
        let Some(window) = self.window.upgrade() else { return };
        if force {
            window.global::<App>().set_at_bottom(true);
        } else if !window.global::<App>().get_at_bottom() {
            return;
        }
        for (timer, delay) in [(&self.scroll_soon, 1), (&self.scroll_later, 90)] {
            let weak = self.window.clone();
            timer.start(slint::TimerMode::SingleShot, Duration::from_millis(delay), move || {
                if let Some(window) = weak.upgrade() {
                    if window.global::<App>().get_at_bottom() {
                        window.invoke_scroll_to_bottom();
                    }
                }
            });
        }
    }

    fn show_toast(&self, message: &str) {
        let Some(window) = self.window.upgrade() else { return };
        window.global::<App>().set_toast(message.into());
        let weak = self.window.clone();
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(4200), move || {
            if let Some(window) = weak.upgrade() {
                window.global::<App>().set_toast(SharedString::new());
            }
        });
    }

    fn rev(&mut self) -> u64 {
        self.next_rev += 1;
        self.next_rev
    }

    /// Lay the transcript out again and hand the interface only the rows that changed.
    fn render(&mut self) {
        let zh = self.zh();
        let ctx = Context { expanded: &self.expanded, running: self.running, status: &self.status, zh };
        let mut out = transcript::render(&self.items, &self.revs, &ctx, &mut self.cache);
        // Inline pictures: what is cached shows now; what is not is fetched once.
        let mut wanted = Vec::new();
        for (row, stamp) in out.rows.iter_mut().zip(out.stamps.iter_mut()) {
            if row.kind != 17 {
                continue;
            }
            let key = row.aux.to_string();
            match self.media.get(&key) {
                Some(Media::Ready(image)) => {
                    row.image = image.clone();
                    row.has_image = true;
                    *stamp = stamp.wrapping_add(1);
                }
                Some(Media::Failed) => {
                    row.level += 10;
                    *stamp = stamp.wrapping_add(2);
                }
                Some(Media::Loading) => {}
                None if key.starts_with('/') || key.starts_with("~/") => wanted.push(key),
                None => {}
            }
        }
        for path in wanted {
            self.media.insert(path.clone(), Media::Loading);
            if let Some(engine) = &self.engine {
                engine.send(Command::FetchFile { path, download: false });
            }
        }
        let old = self.rows.row_count();
        for (k, (row, stamp)) in out.rows.into_iter().zip(out.stamps.iter()).enumerate() {
            if k < old {
                if self.stamps.get(k) != Some(stamp) {
                    self.rows.set_row_data(k, row);
                }
            } else {
                self.rows.push(row);
            }
        }
        let new = out.stamps.len();
        while self.rows.row_count() > new {
            self.rows.remove(self.rows.row_count() - 1);
        }
        self.stamps = out.stamps;
        if let Some(window) = self.window.upgrade() {
            window.global::<App>().set_live_group(out.live_group);
        }
    }

    fn show_agents(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let entries: Vec<AgentEntry> = self
            .agents
            .iter()
            .map(|a| {
                let avatar = self.avatars.get(&a.name);
                AgentEntry {
                    name: a.name.as_str().into(),
                    label: a.label.as_str().into(),
                    chats: a.chats as i32,
                    selected: a.name == self.agent,
                    has_avatar: avatar.is_some(),
                    avatar: avatar.cloned().unwrap_or_default(),
                }
            })
            .collect();
        self.agent_rows.set_vec(entries);
        let picked = self.agents.iter().find(|a| a.name == self.agent);
        app.set_agent_label(picked.map(|a| a.label.as_str()).unwrap_or("Hermes").into());
        let avatar = picked.and_then(|a| self.avatars.get(&a.name));
        app.set_agent_has_avatar(avatar.is_some());
        app.set_agent_avatar(avatar.cloned().unwrap_or_default());
    }

    /// Open the first folded work group (screenshots of the opened state).
    pub fn open_first_group(&mut self) {
        let key = (0..self.rows.row_count()).filter_map(|k| self.rows.row_data(k)).find(|r| r.kind == 12).map(|r| r.key.to_string());
        if let Some(key) = key {
            self.expanded.insert(key);
            self.render();
        }
    }

    /// Open or close a tool call, a reasoning block or a turn's work.
    pub fn toggle(&mut self, key: &str) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_string());
        }
        self.render();
    }

    /// The picker's list: each provider as the webapp heads it (`ANTHROPIC anthropic · 3`), then
    /// its models; a filter keeps the models whose name or provider holds it.
    fn show_models(&mut self) {
        let (model, provider) = &self.model_current;
        let needle = self.model_filter.trim().to_lowercase();
        let mut entries = Vec::new();
        for p in &self.model_providers {
            let provider_hit = needle.is_empty() || p.name.to_lowercase().contains(&needle) || p.slug.to_lowercase().contains(&needle);
            let shown: Vec<&String> = p.models.iter().filter(|m| provider_hit || m.to_lowercase().contains(&needle)).collect();
            if shown.is_empty() {
                continue;
            }
            entries.push(ModelEntry {
                header: true,
                label: format!("{} {} · {}", p.name.to_uppercase(), p.slug, shown.len()).into(),
                provider: p.slug.as_str().into(),
                model: SharedString::new(),
                current: false,
            });
            for m in shown {
                let current = m == model && (p.slug == *provider || p.current || provider.is_empty());
                entries.push(ModelEntry {
                    header: false,
                    label: model_label(m).into(),
                    provider: p.slug.as_str().into(),
                    model: m.as_str().into(),
                    current,
                });
            }
        }
        self.models.set_vec(entries);
    }

    pub fn filter_models(&mut self, text: &str) {
        self.model_filter = text.to_string();
        self.show_models();
    }

    fn show_sessions(&mut self, app: &App) {
        let now = now_secs();
        let zh = self.zh();
        let entry = |s: &SessionRow| SessionEntry {
            group: SharedString::new(),
            id: s.id.as_str().into(),
            title: if s.title.is_empty() {
                if s.preview.is_empty() {
                    "…".into()
                } else {
                    s.preview.as_str().into()
                }
            } else {
                s.title.as_str().into()
            },
            age: age_label(s.last_active, now).into(),
            pinned: s.pinned,
            running: s.running,
        };
        self.pinned.set_vec(self.listed.iter().filter(|s| s.pinned).map(entry).collect::<Vec<_>>());
        // The rest by day: a heading over the first chat of each group.
        let mut last = None;
        let rest: Vec<SessionEntry> = self
            .listed
            .iter()
            .filter(|s| !s.pinned)
            .map(|s| {
                let mut e = entry(s);
                let group = status::day_group(s.last_active, now);
                if last != Some(group) {
                    e.group = status::group_label(group, zh).into();
                    last = Some(group);
                }
                e
            })
            .collect();
        self.sessions.set_vec(rest);
        app.set_session_count(self.listed.len() as i32);
        app.set_session_pinned(self.listed.iter().any(|s| s.id == self.session_id && s.pinned));
    }

    fn show_prompt(&mut self, app: &App) {
        let zh = self.zh();
        match &self.prompt {
            None => {
                app.set_prompt_kind(0);
                self.choices.set_vec(Vec::new());
            }
            Some(prompt) => {
                app.set_prompt_title(prompt.title.as_str().into());
                app.set_prompt_body(prompt.body.as_str().into());
                let entries: Vec<ChoiceEntry> = prompt
                    .choices
                    .iter()
                    .map(|id| {
                        if prompt.clarify {
                            ChoiceEntry { id: id.as_str().into(), label: id.as_str().into(), tone: 1 }
                        } else {
                            let (label, tone) = choice_label(id, zh);
                            ChoiceEntry { id: id.as_str().into(), label: label.into(), tone }
                        }
                    })
                    .collect();
                self.choices.set_vec(entries);
                app.set_prompt_kind(if prompt.clarify { 2 } else { 1 });
            }
        }
    }

    /// Re-render whatever carries interface text produced on this side, after a language change.
    pub fn language_changed(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        self.show_prompt(&window.global::<App>());
        self.show_sessions(&window.global::<App>());
        self.render();
        self.show_efforts();
    }

    pub fn apply(&mut self, update: Update) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        match update {
            Update::Phase(phase) => {
                app.set_phase(match phase {
                    Phase::SignedOut => 0,
                    Phase::Connecting => 1,
                    Phase::Online => 2,
                    Phase::Reconnecting => 3,
                });
                if phase == Phase::SignedOut {
                    app.set_drawer(false);
                    app.set_overlay(0);
                    app.set_password(SharedString::new());
                    app.set_screen(1);
                } else {
                    if phase == Phase::Online {
                        self.online();
                    }
                    app.set_signin_error(SharedString::new());
                    app.set_signin_busy(false);
                    app.set_browser_wait(false);
                    app.set_password(SharedString::new());
                    app.set_token(SharedString::new());
                    app.set_screen(2);
                }
            }
            Update::Settings(settings) => {
                window.global::<Theme>().set_mode(crate::theme_mode(&settings.theme));
                window.global::<Theme>().set_chat_scale(settings.chat_scale.clamp(0.8, 1.6));
                let zh = match settings.language.as_str() {
                    "zh-TW" => true,
                    "en" => false,
                    _ => platform::language().to_lowercase().starts_with("zh"),
                };
                window.global::<Tr>().set_zh(zh);
                if app.get_url().is_empty() {
                    app.set_url(settings.last_url.as_str().into());
                }
                if app.get_username().is_empty() {
                    app.set_username(settings.last_user.as_str().into());
                }
                if !self.artwork_chosen {
                    // One artwork per launch, the next one each time.
                    self.artwork_chosen = true;
                    app.set_artwork((settings.artwork % ARTWORKS) as i32);
                    if let Some(engine) = &self.engine {
                        engine.send(Command::SetArtwork((settings.artwork + 1) % ARTWORKS));
                    }
                }
            }
            Update::Connection { url, user, version } => {
                app.set_host(host_label(&url).into());
                app.set_user(user.into());
                if !version.is_empty() {
                    app.set_server_version(version.into());
                }
            }
            Update::Probe(Ok(probe)) => {
                let password = probe.providers.iter().find(|p| p.password);
                app.set_has_password_provider(password.is_some());
                app.set_password_provider(password.map(|p| p.name.as_str()).unwrap_or("").into());
                let browser: Vec<ProviderEntry> = probe
                    .providers
                    .iter()
                    .filter(|p| !p.password)
                    .map(|p| ProviderEntry { name: p.name.as_str().into(), label: p.display_name.as_str().into(), password: false })
                    .collect();
                // With nothing interactive on offer, the token field is the form.
                app.set_show_token(probe.auth_required && password.is_none() && browser.is_empty());
                self.providers.set_vec(browser);
                app.set_auth_required(probe.auth_required);
                app.set_token_auth(probe.token_auth);
                app.set_host(host_label(&probe.base_url).into());
                app.set_url(probe.base_url.as_str().into());
                if !probe.version.is_empty() {
                    app.set_server_version(probe.version.as_str().into());
                }
                app.set_signin_error(SharedString::new());
                app.set_probe_state(2);
            }
            Update::Probe(Err(message)) => {
                app.set_probe_state(0);
                app.set_signin_error(message.into());
            }
            Update::SignInBusy(busy) => {
                app.set_signin_busy(busy);
                if !busy {
                    app.set_browser_wait(false);
                }
            }
            Update::SignInError(message) => {
                app.set_signin_busy(false);
                app.set_browser_wait(false);
                app.set_signin_error(message.into());
            }
            Update::OpenUrl(url) => {
                app.set_browser_wait(true);
                if let Err(error) = platform::open_url(&url) {
                    app.set_signin_error(format!("Could not open the browser: {error}").into());
                }
            }
            Update::Toast(message) => self.show_toast(&message),
            Update::Sessions(rows) => {
                self.listed = rows;
                self.show_sessions(&app);
            }
            Update::Session(view) => {
                let changed = self.session_id != view.id;
                self.session_id = view.id.clone();
                if self.fast != view.fast {
                    self.fast = view.fast;
                    self.show_efforts();
                }
                if self.cwd != view.cwd {
                    self.cwd = view.cwd.clone();
                    // The panel follows the conversation to its folder.
                    self.fs_path.clear();
                    self.fs_entries.set_vec(Vec::new());
                    if app.get_files_open() {
                        self.fs_refresh();
                    }
                }
                app.set_session_id(view.id.as_str().into());
                app.set_session_title(view.title.as_str().into());
                app.set_model_label(model_label(&view.model).into());
                app.set_workspace(view.workspace.as_str().into());
                app.set_status(view.status.as_str().into());
                app.set_running(view.running);
                if self.running != view.running || self.status != view.status {
                    self.running = view.running;
                    self.status = view.status.clone();
                    self.render();
                }
                app.set_loading(view.loading && view.id.is_empty() == false);
                // A new chat counts as a conversation from the moment its first message is sent.
                app.set_has_session(!view.id.is_empty() || view.loading || view.running);
                app.set_omitted(view.omitted as i32);
                app.set_session_pinned(self.listed.iter().any(|s| s.id == self.session_id && s.pinned));
                if changed {
                    app.set_prompt_answer(SharedString::new());
                    if self.editing.take().is_some() {
                        app.set_editing(false);
                    }
                }
                if self.model != view.model || self.reasoning != view.reasoning {
                    self.model = view.model.clone();
                    self.reasoning = view.reasoning.clone();
                    self.show_efforts();
                }
                // What the model can do decides the reasoning levels on offer.
                if !self.model.is_empty() && self.models_asked_for != self.model && !self.model_providers.iter().any(|p| p.models.contains(&self.model)) {
                    self.models_asked_for = self.model.clone();
                    if let Some(engine) = &self.engine {
                        engine.send(Command::LoadModels);
                    }
                }
            }
            Update::Items(items) => {
                self.cache.clear();
                self.expanded.clear();
                self.revs = items.iter().map(|_| 0).collect();
                for r in self.revs.iter_mut() {
                    self.next_rev += 1;
                    *r = self.next_rev;
                }
                self.items = items;
                self.render();
                self.follow(true);
            }
            Update::ItemAppended(item) => {
                // The person's own message always comes into view; anything else only follows.
                let own = item.kind == ItemKind::User;
                let rev = self.rev();
                self.items.push(item);
                self.revs.push(rev);
                self.render();
                self.follow(own);
            }
            Update::ItemUpdated(index, item) => {
                let rev = self.rev();
                if index < self.items.len() {
                    self.items[index] = item;
                    self.revs[index] = rev;
                } else if index == self.items.len() {
                    self.items.push(item);
                    self.revs.push(rev);
                } else {
                    return;
                }
                self.render();
                self.follow(false);
            }
            Update::Prompt(prompt) => {
                if let Some(p) = prompt.as_ref().filter(|p| self.prompt.as_ref().map(|q| q.prompt_id != p.prompt_id).unwrap_or(true)) {
                    self.prompt_arrived(p);
                }
                self.prompt = prompt;
                self.show_prompt(&app);
                self.follow(false);
            }
            Update::Agents { agents, selected } => {
                self.agents = agents;
                self.agent = selected;
                self.show_agents();
            }
            Update::Avatar { profile, data } => {
                if let Some(image) = decode_image(&data) {
                    self.avatars.insert(profile, image);
                    self.show_agents();
                }
            }
            Update::Models { providers, model, provider } => {
                self.model_providers = providers;
                self.model_current = (model.clone(), provider);
                self.show_models();
                if !model.is_empty() && self.model.is_empty() {
                    self.model = model;
                }
                self.show_efforts();
            }
            Update::Completions { text, items, replace_from } => self.show_completions(text, items, replace_from),
            Update::Prefill(text) => self.prefill(&text),
            Update::Api { call, result } => self.api_answered(call, result),
            Update::FileFailed { path, message, download } => {
                if !download && matches!(self.media.get(&path), Some(Media::Loading)) {
                    self.media.insert(path, Media::Failed);
                    self.render();
                } else {
                    if self.previewing == path && app.get_overlay() == 10 {
                        app.set_preview_message(message.as_str().into());
                        app.set_preview_state(3);
                    }
                    self.show_toast(&message);
                }
            }
            Update::File { path, name, mime, bytes, download } => self.file_arrived(path, name, mime, bytes, download),
            Update::Todos(todos) => self.show_todos(todos),
            Update::Queue(queue) => self.show_queue(queue),
            Update::Usage(usage) => self.show_usage(usage),
            Update::TurnFinished { title, text } => self.turn_finished(&title, &text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_choices_are_labelled() {
        assert_eq!(choice_label("once", false), ("Allow once".to_string(), 0));
        assert_eq!(choice_label("deny", true), ("拒絕".to_string(), 2));
        assert_eq!(choice_label("custom", false), ("custom".to_string(), 1));
    }
}
