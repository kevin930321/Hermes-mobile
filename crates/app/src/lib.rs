//! Hermes Mobile: the interface (Slint, `ui/*.slint`) wired to the client engine
//! (`hermes-core`). On Android the system loads this library and calls [`android_main`]; on a
//! desktop host the `hermes-mobile` binary calls [`run`], which is how the interface is
//! developed and how CI renders its screenshots.

slint::include_modules!();

mod bridge;
mod platform;
#[cfg(not(target_os = "android"))]
pub mod shots;
mod transcript;

use bridge::Ui;
use hermes_core::auth::{Probe, Provider};
use hermes_core::{demo, Command, Engine, Phase, Settings, Update};
use slint::{ComponentHandle, Model};
use std::cell::RefCell;
use std::rc::Rc;

thread_local! {
    /// The interface state, owned by the UI thread.
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with_ui(f: impl FnOnce(&mut Ui)) {
    UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            f(ui);
        }
    });
}

fn install_ui(window: &AppWindow, engine: Option<Engine>) {
    UI.with(|cell| *cell.borrow_mut() = Some(Ui::new(window, engine)));
}

/// Connect the interface's intents to engine commands. Without an engine (demo scenes) the
/// intents that need one do nothing; the purely visual ones still work.
fn wire(window: &AppWindow, engine: Option<Engine>) {
    let send: Rc<dyn Fn(Command)> = Rc::new(move |command| {
        if let Some(engine) = &engine {
            engine.send(command);
        }
    });
    let app = window.global::<App>();
    let weak = window.as_weak();

    app.on_probe({
        let (send, weak) = (send.clone(), weak.clone());
        move |url| {
            if let Some(window) = weak.upgrade() {
                let app = window.global::<App>();
                app.set_signin_error("".into());
                app.set_probe_state(1);
            }
            send(Command::Probe { url: url.to_string() });
        }
    });
    app.on_reset_probe({
        let weak = weak.clone();
        move || {
            if let Some(window) = weak.upgrade() {
                let app = window.global::<App>();
                app.set_probe_state(0);
                app.set_signin_error("".into());
                app.set_show_token(false);
                app.set_browser_wait(false);
            }
        }
    });
    app.on_sign_in_password({
        let (send, weak) = (send.clone(), weak.clone());
        move || {
            let Some(window) = weak.upgrade() else { return };
            let app = window.global::<App>();
            app.set_signin_error("".into());
            send(Command::SignInPassword {
                url: app.get_url().to_string(),
                provider: app.get_password_provider().to_string(),
                username: app.get_username().trim().to_string(),
                password: app.get_password().to_string(),
            });
        }
    });
    app.on_sign_in_token({
        let (send, weak) = (send.clone(), weak.clone());
        move || {
            let Some(window) = weak.upgrade() else { return };
            let app = window.global::<App>();
            app.set_signin_error("".into());
            send(Command::SignInToken { url: app.get_url().to_string(), token: app.get_token().to_string() });
        }
    });
    app.on_sign_in_browser({
        let (send, weak) = (send.clone(), weak.clone());
        move |provider| {
            let Some(window) = weak.upgrade() else { return };
            let app = window.global::<App>();
            app.set_signin_error("".into());
            send(Command::SignInBrowser { url: app.get_url().to_string(), provider: provider.to_string() });
        }
    });
    app.on_cancel_sign_in({
        let send = send.clone();
        move || send(Command::CancelSignIn)
    });
    app.on_sign_out({
        let (send, weak) = (send.clone(), weak.clone());
        move || {
            if let Some(window) = weak.upgrade() {
                window.global::<App>().set_probe_state(0);
            }
            send(Command::SignOut);
        }
    });
    app.on_new_chat({
        let send = send.clone();
        move || send(Command::NewSession)
    });
    app.on_open_session({
        let send = send.clone();
        move |id| send(Command::OpenSession(id.to_string()))
    });
    app.on_send(|text| {
        with_ui(|ui| {
            ui.send(&text);
            ui.follow(true);
        })
    });
    app.on_send_edit(|text| {
        with_ui(|ui| {
            ui.send_edit(&text);
            ui.follow(true);
        })
    });
    app.on_open_file(|path| with_ui(|ui| ui.open_file(&path)));
    app.on_show_page(|page| with_ui(|ui| ui.show_page(page)));
    app.on_load_skills(|| with_ui(|ui| ui.load_skills()));
    app.on_filter_skills(|| with_ui(|ui| ui.filter_skills()));
    app.on_toggle_skill(|name, on| with_ui(|ui| ui.toggle_skill(&name, on)));
    app.on_open_skill(|name| with_ui(|ui| ui.open_skill(&name)));
    app.on_new_skill(|| with_ui(|ui| ui.new_skill()));
    app.on_load_memory(|tab| with_ui(|ui| ui.load_memory(tab)));
    app.on_save_memory(|text| with_ui(|ui| ui.save_memory(&text)));
    app.on_load_config(|| with_ui(|ui| ui.load_config()));
    app.on_save_config(|text| with_ui(|ui| ui.save_config(&text)));
    app.on_save_editor(|name, text| with_ui(|ui| ui.save_editor(&name, &text)));
    app.on_fs_open(|path| with_ui(|ui| ui.fs_open(&path)));
    app.on_fs_up(|| with_ui(|ui| ui.fs_up()));
    app.on_fs_refresh(|| with_ui(|ui| ui.fs_refresh()));
    app.on_edit_file(|path| with_ui(|ui| ui.edit_file(&path)));
    app.on_attach_path(|path| with_ui(|ui| ui.attach_path(&path)));
    app.on_copy_path(|path| with_ui(|ui| ui.copy_text(&path)));
    app.on_rename_item(|kind, target, name| with_ui(|ui| ui.rename_item(kind, &target, &name)));
    app.on_delete_item(|kind, target| with_ui(|ui| ui.delete_item(kind, &target)));
    app.on_download_file(|path| with_ui(|ui| ui.download_file(&path)));
    app.on_steer_queued(|id| with_ui(|ui| ui.steer_queued(&id)));
    app.on_cancel_queued(|id| with_ui(|ui| ui.cancel_queued(&id, false)));
    app.on_edit_queued(|id| with_ui(|ui| ui.cancel_queued(&id, true)));
    app.on_archive_session(|id| with_ui(|ui| ui.archive(&id)));
    app.on_compress(|| with_ui(|ui| ui.compress()));
    app.on_copy_text(|text| with_ui(|ui| ui.copy_text(&text)));
    app.on_open_picker(|| with_ui(|ui| ui.open_picker()));
    app.on_set_thinking(|on| with_ui(|ui| ui.set_thinking(on)));
    app.on_set_fast(|on| with_ui(|ui| ui.set_fast(on)));
    app.on_remove_attachment(|id| with_ui(|ui| ui.remove_attachment(&id)));
    app.on_copy_item(|key| with_ui(|ui| ui.copy_item(&key)));
    app.on_retry(|| with_ui(|ui| ui.retry()));
    app.on_begin_edit(|key| with_ui(|ui| ui.begin_edit(&key)));
    app.on_cancel_edit(|| with_ui(|ui| ui.cancel_edit()));
    app.on_draft_edited(|text| with_ui(|ui| ui.draft_edited(&text)));
    app.on_pick_completion(|index| with_ui(|ui| ui.pick_completion(index.max(0) as usize)));
    app.on_pick_effort(|effort| with_ui(|ui| ui.pick_effort(&effort)));
    app.on_stop({
        let send = send.clone();
        move || send(Command::Interrupt)
    });
    app.on_search({
        let send = send.clone();
        move |query| send(Command::Search(query.trim().to_string()))
    });
    app.on_refresh({
        let send = send.clone();
        move || {
            send(Command::Reconnect);
            send(Command::RefreshSessions);
        }
    });
    app.on_load_models({
        let send = send.clone();
        move || send(Command::LoadModels)
    });
    app.on_filter_models(|text| with_ui(|ui| ui.filter_models(&text)));
    app.on_pick_model({
        let send = send.clone();
        move |provider, model| send(Command::SetModel { provider: provider.to_string(), model: model.to_string() })
    });
    app.on_approve({
        let send = send.clone();
        move |choice| send(Command::Approve { choice: choice.to_string() })
    });
    app.on_clarify({
        let send = send.clone();
        move |answer| send(Command::Clarify { answer: answer.to_string() })
    });
    app.on_rename_chat({
        let send = send.clone();
        move |id, title| send(Command::Rename { id: id.to_string(), title: title.to_string() })
    });
    app.on_delete_chat({
        let send = send.clone();
        move |id| send(Command::Delete { id: id.to_string() })
    });
    app.on_pin_chat({
        let send = send.clone();
        move |id, pinned| send(Command::Pin { id: id.to_string(), pinned })
    });
    app.on_set_theme({
        let (send, weak) = (send.clone(), weak.clone());
        move |mode| {
            if let Some(window) = weak.upgrade() {
                window.global::<Theme>().set_mode(mode);
            }
            send(Command::SetTheme(theme_name(mode).to_string()));
        }
    });
    app.on_set_chat_scale({
        let (send, weak) = (send.clone(), weak.clone());
        move |scale| {
            // Steps of 5%, within the range the conversation stays readable in.
            let scale = ((scale * 20.0).round() / 20.0).clamp(0.8, 1.6);
            if let Some(window) = weak.upgrade() {
                window.global::<Theme>().set_chat_scale(scale);
            }
            send(Command::SetChatScale(scale));
        }
    });
    app.on_set_zh({
        let (send, weak) = (send.clone(), weak.clone());
        move |zh| {
            if let Some(window) = weak.upgrade() {
                window.global::<Tr>().set_zh(zh);
            }
            with_ui(|ui| ui.language_changed());
            send(Command::SetLanguage(if zh { "zh-TW" } else { "en" }.to_string()));
        }
    });
    app.on_toggle(|key| with_ui(|ui| ui.toggle(&key)));
    app.on_select_agent({
        let send = send.clone();
        move |name| send(Command::SelectAgent(name.to_string()))
    });
    app.on_open_link(|url| {
        // Only web links leave the app; anything else in a reply stays text.
        if url.starts_with("https://") || url.starts_with("http://") {
            let _ = platform::open_url(&url);
        }
    });
}

/// Put a canned screen on the window (screenshots, the emulator job, design work).
/// The stored name of a theme mode, and back: `system` follows Android's dark setting.
pub(crate) fn theme_name(mode: i32) -> &'static str {
    match mode {
        1 => "dark",
        2 => "light",
        _ => "system",
    }
}

pub(crate) fn theme_mode(name: &str) -> i32 {
    match name {
        "dark" => 1,
        "light" => 2,
        _ => 0,
    }
}

pub(crate) fn show_scene(window: &AppWindow, scene: &str) {
    // `light-<scene>` is the scene in the light theme.
    let (light, scene) = match scene.strip_prefix("light-") {
        Some(rest) => (true, rest),
        None => (false, scene),
    };
    let app = window.global::<App>();
    app.set_drawer(false);
    app.set_overlay(0);
    app.set_probe_state(0);
    app.set_todos_open(false);
    app.set_page(0);
    app.set_files_open(false);
    window.global::<Theme>().set_mode(1);
    window.global::<Tr>().set_zh(false);
    let updates = match scene {
        "signin" => vec![
            Update::Phase(Phase::SignedOut),
            Update::Probe(Ok(Probe {
                base_url: "http://192.168.1.20:9120".into(),
                auth_required: true,
                providers: vec![
                    Provider { name: "basic".into(), display_name: "Username and password".into(), password: true },
                    Provider { name: "nous".into(), display_name: "Nous Research".into(), password: false },
                ],
                token_auth: true,
                version: "1.0.3".into(),
            })),
        ],
        "address" => vec![Update::Phase(Phase::SignedOut)],
        "new" => demo::new_chat(),
        "approval" => demo::approval(),
        "running" => demo::conversation(true),
        "tasks" => demo::busy(),
        "media" => demo::media(),
        "files" | "preview" => demo::files(),
        _ => demo::conversation(false),
    };
    with_ui(|ui| {
        ui.reset_compose();
        ui.apply(Update::Settings(Settings::default()));
        for update in updates {
            ui.apply(update);
        }
        // A portrait for the demo agent (the app's own icon art).
        ui.apply(Update::Avatar { profile: "echo".into(), data: include_bytes!("../assets/brand/icon.png").to_vec() });
    });
    match scene {
        "drawer" => app.set_drawer(true),
        "models" => app.set_overlay(1),
        "actions" => {
            app.set_target_id("s-now".into());
            app.set_target_title("Outline the 3 key milestones for the Q4 desktop workspace launch".into());
            app.set_overlay(2);
        }
        "settings" => app.set_overlay(5),
        "work" => with_ui(|ui| ui.open_first_group()),
        "attach" => {
            with_ui(|ui| ui.demo_attachments());
            app.set_draft("/mo".into());
            with_ui(|ui| {
                ui.apply(Update::Completions { text: "/mo".into(), items: demo::completions(), replace_from: 0 });
            });
        }
        "menu" => {
            let key = app.get_rows().row_data(0).map(|r| r.key).unwrap_or_default();
            app.set_menu_key(key);
            app.set_overlay(6);
        }
        "edit" => {
            let key = app.get_rows().row_data(0).map(|r| r.key.to_string()).unwrap_or_default();
            with_ui(|ui| ui.begin_edit(&key));
        }
        "effort" => app.set_overlay(8),
        "tasks" => app.set_todos_open(true),
        "media" => with_ui(|ui| ui.demo_media()),
        // The emulator job checks that the system file manager opens over the app.
        "picker" => {
            let timer = Box::leak(Box::new(slint::Timer::default()));
            timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(1500), || with_ui(|ui| ui.open_picker()));
        }
        "skills" | "memory" | "config" | "files-panel" | "editor" => {
            with_ui(|ui| ui.demo_pages());
            match scene {
                "skills" => app.set_page(1),
                "memory" => app.set_page(2),
                "config" => app.set_page(3),
                "files-panel" => app.set_files_open(true),
                _ => with_ui(|ui| {
                    ui.open_skill("rust-ci");
                    ui.apply(Update::Api {
                        call: hermes_core::Api::SkillRead { name: "rust-ci".into() },
                        result: Ok(serde_json::json!({"name": "rust-ci", "path": "~/.hermes/skills/coding/rust-ci/SKILL.md", "content": "---\nname: rust-ci\ndescription: Build and test a Rust workspace in GitHub Actions without building locally.\n---\n\n# Rust CI\n\n1. Push the branch.\n2. Watch `gh run list` until the run settles.\n3. Read failing job logs with `gh api …/jobs/<id>/logs`.\n"})),
                    });
                }),
            }
        }
        "preview" => with_ui(|ui| {
            let path = "/home/ubuntu/.hermes/reports/apify-factory-feasibility-2026-12-11.md";
            ui.open_file(path);
            ui.apply(Update::File {
                path: path.into(),
                name: "apify-factory-feasibility-2026-12-11.md".into(),
                mime: "text/markdown".into(),
                bytes: demo::PREVIEW_REPORT.as_bytes().to_vec(),
                download: false,
            });
        }),
        "light" => window.global::<Theme>().set_mode(2),
        "more" => app.set_overlay(13),
        "view" => app.set_overlay(14),
        "zh" => {
            window.global::<Tr>().set_zh(true);
            with_ui(|ui| ui.language_changed());
        }
        _ => {}
    }
    // Scenes are drawn dark unless named light, whatever the host's own scheme is.
    window.global::<Theme>().set_mode(if light || scene == "light" { 2 } else { 1 });
}

/// Create the window and run until it closes.
pub fn run() -> Result<(), slint::PlatformError> {
    let window = AppWindow::new()?;
    let scene = platform::demo_scene();
    if !scene.is_empty() {
        install_ui(&window, None);
        wire(&window, None);
        show_scene(&window, &scene);
        return window.run();
    }
    // The interface state exists before the engine starts, so its very first updates land.
    install_ui(&window, None);
    let engine = Engine::start(platform::data_dir(), |update| {
        let _ = slint::invoke_from_event_loop(move || with_ui(|ui| ui.apply(update)));
    });
    with_ui(|ui| ui.set_engine(engine.clone()));
    wire(&window, Some(engine));
    window.run()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    use slint::android::android_activity::{MainEvent, PollEvent};
    platform::set_app(app.clone());
    // Off screen, a finished reply becomes a notification; back on screen, dial again at once
    // (Android may have dropped the connection while the app was away).
    slint::android::init_with_event_listener(app, |event| {
        if let PollEvent::Main(main) = event {
            match main {
                MainEvent::Pause | MainEvent::Stop => platform::set_background(true),
                MainEvent::Resume { .. } | MainEvent::Start => {
                    let was_away = platform::in_background();
                    platform::set_background(false);
                    if was_away {
                        let _ = slint::invoke_from_event_loop(|| {
                            with_ui(|ui| ui.came_back());
                        });
                    }
                }
                _ => {}
            }
        }
    })
    .expect("the Android backend starts");
    if let Err(error) = run() {
        eprintln!("hermes-mobile: {error}");
    }
}
