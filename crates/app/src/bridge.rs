//! Engine updates → interface state. Everything here runs on the UI thread.

use crate::{platform, App, AppWindow, ChoiceEntry, ModelEntry, ProviderEntry, Row, SessionEntry, Theme, Tr};
use hermes_core::markdown::{parse_blocks, sanitize_inline, strip_inline, table_text, Block};
use hermes_core::protocol::model_label;
use hermes_core::util::{age_label, host_label, now_secs};
use hermes_core::{Command, Engine, Item, ItemKind, Phase, Prompt, SessionRow, ToolStatus, Update};
use slint::{ComponentHandle, Model, ModelRc, SharedString, StyledText, VecModel};
use std::rc::Rc;
use std::time::Duration;

/// How many launch artworks ship (`ui/app.slint` maps the index to an image).
pub const ARTWORKS: u32 = 5;

fn rich(text: &str) -> StyledText {
    StyledText::from_markdown(&sanitize_inline(text)).unwrap_or_else(|_| StyledText::from_plain_text(text))
}

fn row(kind: i32, gap: i32) -> Row {
    Row { kind, gap, ..Default::default() }
}

/// The rows one transcript item renders as. `first` is the first item of the conversation
/// (no space above it).
pub fn rows_for(item: &Item, first: bool) -> Vec<Row> {
    let lead = |gap: i32| if first { 0 } else { gap };
    match item.kind {
        // 30px between turns (`--portal-conversation-turn-gap`).
        ItemKind::User => vec![Row { text: item.text.as_str().into(), ..row(0, lead(30)) }],
        ItemKind::Assistant => {
            let mut rows = Vec::new();
            let mut previous_list = false;
            for block in parse_blocks(&item.text) {
                // 20px under the prompt (`--turn-block-gap`), 12px between paragraphs.
                let gap = if rows.is_empty() { lead(20) } else { 12 };
                let is_list = matches!(block, Block::ListItem { .. });
                let r = match block {
                    Block::Paragraph(text) => Row { rich: rich(&text), ..row(1, gap) },
                    Block::Heading { level, text } => {
                        Row { text: strip_inline(&text).into(), level: level as i32, ..row(2, if rows.is_empty() { gap } else { 18 }) }
                    }
                    Block::Code { lang, text } => Row { text: text.into(), aux: lang.into(), ..row(3, gap) },
                    Block::ListItem { marker, depth, text } => {
                        Row { rich: rich(&text), aux: marker.into(), level: depth as i32, ..row(4, if previous_list { 6 } else { gap }) }
                    }
                    Block::Quote(text) => Row { rich: rich(&text), ..row(5, gap) },
                    Block::Rule => row(6, gap + 4),
                    Block::Table(cells) => Row { text: table_text(&cells).into(), ..row(11, gap) },
                };
                previous_list = is_list;
                rows.push(r);
            }
            if let Some(last) = rows.last_mut() {
                last.busy = item.streaming;
            }
            rows
        }
        ItemKind::Thinking => vec![Row { text: item.text.trim().into(), busy: item.streaming, ..row(8, lead(14)) }],
        ItemKind::Tool => {
            let mut detail = item.detail.clone();
            if let Some(seconds) = item.duration.filter(|s| *s >= 1.0) {
                detail = if detail.is_empty() { format!("{seconds:.0}s") } else { format!("{detail} · {seconds:.0}s") };
            }
            vec![Row {
                text: item.title.as_str().into(),
                aux: detail.into(),
                extra: item.text.as_str().into(),
                level: match item.status {
                    ToolStatus::Running => 0,
                    ToolStatus::Done => 1,
                    ToolStatus::Failed => 2,
                },
                busy: item.streaming,
                ..row(7, lead(8))
            }]
        }
        ItemKind::Notice => vec![Row { text: item.text.as_str().into(), ..row(9, lead(18)) }],
        ItemKind::Error => vec![Row { text: item.text.as_str().into(), ..row(10, lead(14)) }],
    }
}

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
    /// How many rows each transcript item currently occupies, in order.
    counts: Vec<usize>,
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
}

impl Ui {
    pub fn new(window: &AppWindow, engine: Option<Engine>) -> Self {
        let ui = Ui {
            window: window.as_weak(),
            engine,
            rows: Rc::new(VecModel::default()),
            counts: Vec::new(),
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
        };
        let app = window.global::<App>();
        app.set_rows(ModelRc::from(ui.rows.clone()));
        app.set_pinned(ModelRc::from(ui.pinned.clone()));
        app.set_sessions(ModelRc::from(ui.sessions.clone()));
        app.set_models(ModelRc::from(ui.models.clone()));
        app.set_providers(ModelRc::from(ui.providers.clone()));
        app.set_prompt_choices(ModelRc::from(ui.choices.clone()));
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

    fn rebuild_rows(&mut self, items: &[Item]) {
        let mut all = Vec::new();
        self.counts.clear();
        for (index, item) in items.iter().enumerate() {
            let rows = rows_for(item, index == 0);
            self.counts.push(rows.len());
            all.extend(rows);
        }
        self.rows.set_vec(all);
    }

    fn append_item(&mut self, item: &Item) {
        let rows = rows_for(item, self.counts.is_empty());
        self.counts.push(rows.len());
        for r in rows {
            self.rows.push(r);
        }
    }

    /// Replace one item's rows in place, touching only the rows that changed: a streaming
    /// reply rewrites its last block many times a second, and nothing above it should move.
    fn update_item(&mut self, index: usize, item: &Item) {
        if index >= self.counts.len() {
            // An update for an item this view has not been given yet: treat it as the append.
            if index == self.counts.len() {
                self.append_item(item);
            }
            return;
        }
        let offset: usize = self.counts[..index].iter().sum();
        let old = self.counts[index];
        let new_rows = rows_for(item, index == 0);
        let new = new_rows.len();
        for (k, r) in new_rows.into_iter().enumerate() {
            if k < old {
                if self.rows.row_data(offset + k).as_ref() != Some(&r) {
                    self.rows.set_row_data(offset + k, r);
                }
            } else {
                self.rows.insert(offset + k, r);
            }
        }
        for _ in new..old {
            self.rows.remove(offset + new);
        }
        self.counts[index] = new;
    }

    fn show_sessions(&mut self, app: &App) {
        let now = now_secs();
        let entry = |s: &SessionRow| SessionEntry {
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
        self.sessions.set_vec(self.listed.iter().filter(|s| !s.pinned).map(entry).collect::<Vec<_>>());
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
                    app.set_signin_error(SharedString::new());
                    app.set_signin_busy(false);
                    app.set_browser_wait(false);
                    app.set_password(SharedString::new());
                    app.set_token(SharedString::new());
                    app.set_screen(2);
                }
            }
            Update::Settings(settings) => {
                window.global::<Theme>().set_dark(settings.theme != "light");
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
                app.set_session_id(view.id.as_str().into());
                app.set_session_title(view.title.as_str().into());
                app.set_model_label(model_label(&view.model).into());
                app.set_workspace(view.workspace.as_str().into());
                app.set_status(view.status.as_str().into());
                app.set_running(view.running);
                app.set_loading(view.loading && view.id.is_empty() == false);
                // A new chat counts as a conversation from the moment its first message is sent.
                app.set_has_session(!view.id.is_empty() || view.loading || view.running);
                app.set_omitted(view.omitted as i32);
                app.set_session_pinned(self.listed.iter().any(|s| s.id == self.session_id && s.pinned));
                if changed {
                    app.set_prompt_answer(SharedString::new());
                }
            }
            Update::Items(items) => {
                self.rebuild_rows(&items);
                self.follow(true);
            }
            Update::ItemAppended(item) => {
                // The person's own message always comes into view; anything else only follows.
                let own = item.kind == ItemKind::User;
                self.append_item(&item);
                self.follow(own);
            }
            Update::ItemUpdated(index, item) => {
                self.update_item(index, &item);
                self.follow(false);
            }
            Update::Prompt(prompt) => {
                self.prompt = prompt;
                self.show_prompt(&app);
                self.follow(false);
            }
            Update::Models { providers, model, provider } => {
                let mut entries = Vec::new();
                for p in &providers {
                    entries.push(ModelEntry {
                        header: true,
                        label: p.name.to_uppercase().into(),
                        provider: p.slug.as_str().into(),
                        model: SharedString::new(),
                        current: false,
                    });
                    for m in &p.models {
                        let current = *m == model && (p.slug == provider || p.current || provider.is_empty());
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: ItemKind, text: &str) -> Item {
        let mut t = hermes_core::model::Transcript::new();
        match kind {
            ItemKind::User => {
                t.push_user(text);
            }
            ItemKind::Assistant => {
                t.apply_event("message.delta", &serde_json::json!({ "text": text }));
            }
            _ => {
                t.push_notice(text);
            }
        }
        t.items.remove(0)
    }

    #[test]
    fn a_reply_becomes_one_row_per_block() {
        let reply = item(ItemKind::Assistant, "Intro\n\n## Steps\n\n1. one\n2. two\n\n```sh\nls\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |");
        let rows = rows_for(&reply, false);
        let kinds: Vec<i32> = rows.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, vec![1, 2, 4, 4, 3, 11]);
        let gaps: Vec<i32> = rows.iter().map(|r| r.gap).collect();
        assert_eq!(gaps, vec![20, 18, 12, 6, 12, 12]);
        assert_eq!(rows[1].text, "Steps");
        assert_eq!(rows[2].aux, "1.");
        assert_eq!(rows[4].aux, "sh");
        assert!(rows[5].text.contains("─"));
        // Only the last row of a streaming reply is marked as still being written.
        assert!(rows[5].busy && !rows[0].busy);
    }

    #[test]
    fn the_first_item_has_no_space_above() {
        assert_eq!(rows_for(&item(ItemKind::User, "hi"), true)[0].gap, 0);
        assert_eq!(rows_for(&item(ItemKind::User, "hi"), false)[0].gap, 30);
        assert_eq!(rows_for(&item(ItemKind::Notice, "note"), false)[0].kind, 9);
    }

    #[test]
    fn approval_choices_are_labelled() {
        assert_eq!(choice_label("once", false), ("Allow once".to_string(), 0));
        assert_eq!(choice_label("deny", true), ("拒絕".to_string(), 2));
        assert_eq!(choice_label("custom", false), ("custom".to_string(), 1));
    }
}
