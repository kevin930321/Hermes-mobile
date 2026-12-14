//! Composing a message: files to attach (picked in the system's file manager), `/` command
//! suggestions, editing an earlier message, copying, the reasoning menu, and saying a turn
//! finished while the app is not on screen.

use super::Ui;
use crate::{platform, App, AttachmentEntry, CompletionEntry, EffortEntry, Tr};
use hermes_core::protocol::Completion;
use hermes_core::{Command, ItemKind, Upload};
use slint::{ComponentHandle, Model, SharedString};
use std::time::Duration;

/// At most this many files go with one message.
const MAX_ATTACHMENTS: usize = 10;
/// Larger photos are scaled down before they are sent.
const MAX_SIDE: u32 = 2048;
const MAX_BYTES: usize = 3 * 1024 * 1024;

/// Hermes' reasoning levels, in ascending order (the webapp's `REASONING_EFFORTS`).
pub const REASONING_EFFORTS: [&str; 7] = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
/// The level a conversation runs with when nothing says otherwise.
pub const DEFAULT_EFFORT: &str = "medium";

/// A file waiting to go with the next message.
pub struct Attached {
    pub id: u64,
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub thumb: Option<slint::Image>,
}

impl Attached {
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/") && !self.mime.contains("svg")
    }
}

/// A picture decoded for the interface, at most `side` px on a side.
pub fn decode_scaled(bytes: &[u8], side: u32) -> Option<slint::Image> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let decoded = if decoded.width() > side || decoded.height() > side { decoded.thumbnail(side, side) } else { decoded };
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(rgba.as_raw(), w, h)))
}

/// A photo as it is sent: as stored when small enough, otherwise scaled down to a JPEG.
pub fn prepare_upload(name: &str, mime: &str, bytes: Vec<u8>) -> Result<Upload, String> {
    let kept = matches!(mime, "image/jpeg" | "image/png" | "image/webp" | "image/gif");
    let dimensions = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().ok().and_then(|r| r.into_dimensions().ok());
    let small = dimensions.is_some_and(|(w, h)| w <= MAX_SIDE && h <= MAX_SIDE);
    if kept && small && bytes.len() <= MAX_BYTES {
        return Ok(Upload { name: name.to_string(), bytes });
    }
    let decoded = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    let scaled = if decoded.width() > MAX_SIDE || decoded.height() > MAX_SIDE { decoded.thumbnail(MAX_SIDE, MAX_SIDE) } else { decoded };
    let mut out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
    scaled.to_rgb8().write_with_encoder(encoder).map_err(|e| e.to_string())?;
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    Ok(Upload { name: format!("{}.jpg", if stem.is_empty() { "photo" } else { stem }), bytes: out })
}

/// The pill's compact word for a level (the webapp's `SHORT_LABELS`).
pub fn effort_short(effort: &str) -> String {
    match effort {
        "none" | "false" | "disabled" => "Off".into(),
        "minimal" => "Min".into(),
        "low" => "Low".into(),
        "medium" => "Med".into(),
        "high" => "High".into(),
        "xhigh" => "XHigh".into(),
        "max" => "Max".into(),
        "ultra" => "Ultra".into(),
        other => other.to_string(),
    }
}

/// The menu's word for a level (the webapp's `shell.modelOptions` strings).
pub fn effort_word(effort: &str, zh: bool) -> String {
    let (en, tw) = match effort {
        "minimal" => ("Minimal", "最小"),
        "low" => ("Low", "低"),
        "medium" => ("Medium", "中"),
        "high" => ("High", "高"),
        "xhigh" => ("Extra High", "極高"),
        "max" => ("Max", "最高"),
        "ultra" => ("Ultra", "超高"),
        other => return other.to_string(),
    };
    if zh { tw } else { en }.to_string()
}

/// The levels the menu offers: the model's declared ones, in Hermes' order, else all of them.
pub fn effort_choices(declared: &[String]) -> Vec<&'static str> {
    if declared.is_empty() {
        REASONING_EFFORTS.to_vec()
    } else {
        REASONING_EFFORTS.iter().copied().filter(|l| declared.iter().any(|d| d == l)).collect()
    }
}

/// The message text without the `[image: …]` lines the app shows for attached photos.
pub fn editable_text(shown: &str) -> String {
    shown.lines().filter(|l| !(l.starts_with("[image: ") && l.ends_with(']'))).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// A typed `/` command still being written: one line, no space yet.
pub fn wants_completion(draft: &str) -> bool {
    draft.starts_with('/') && !draft.contains(char::is_whitespace)
}

impl Ui {
    // ---- files to attach ----

    /// Open the system's file manager; what is picked is read once it answers.
    pub fn open_picker(&mut self) {
        if let Err(error) = platform::pick_files() {
            let zh = self.zh();
            self.show_toast(&if zh { format!("無法開啟檔案選擇器：{error}") } else { format!("Could not open the file picker: {error}") });
            return;
        }
        // The answer arrives when the app comes back: ask for it until it is there.
        let mut tries = 0;
        self.picker_timer.start(slint::TimerMode::Repeated, Duration::from_millis(350), move || {
            tries += 1;
            let answer = platform::take_picked();
            if answer.is_some() || tries > 3000 {
                crate::with_ui(|ui| ui.picker_timer.stop());
            }
            if let Some(uris) = answer {
                std::thread::spawn(move || {
                    for uri in uris {
                        let picked = platform::read_picked(&uri);
                        let _ = slint::invoke_from_event_loop(move || crate::with_ui(|ui| ui.add_picked(picked)));
                    }
                });
            }
        });
    }

    fn add_picked(&mut self, picked: Result<platform::Picked, String>) {
        match picked {
            Ok(file) => {
                eprintln!("hermes-mobile: attached {} ({} bytes, {})", file.name, file.bytes.len(), file.mime);
                self.attach(file.name, file.mime, file.bytes)
            }
            Err(error) => self.show_toast(&error),
        }
    }

    pub(super) fn attach(&mut self, name: String, mime: String, bytes: Vec<u8>) {
        if self.attached.len() >= MAX_ATTACHMENTS {
            let zh = self.zh();
            self.show_toast(&if zh {
                format!("一則訊息最多附加 {MAX_ATTACHMENTS} 個檔案")
            } else {
                format!("Up to {MAX_ATTACHMENTS} files per message")
            });
            return;
        }
        let mime = if mime.is_empty() { guess_mime(&name).to_string() } else { mime };
        self.next_attachment += 1;
        let mut file = Attached { id: self.next_attachment, name, mime, bytes, thumb: None };
        if file.is_image() {
            file.thumb = decode_scaled(&file.bytes, 256);
        }
        self.attached.push(file);
        self.show_attachments();
    }

    pub fn remove_attachment(&mut self, id: &str) {
        self.attached.retain(|a| a.id.to_string() != id);
        self.show_attachments();
    }

    pub(super) fn show_attachments(&mut self) {
        let entries: Vec<AttachmentEntry> = self
            .attached
            .iter()
            .map(|a| AttachmentEntry {
                id: a.id.to_string().into(),
                has_thumb: a.thumb.is_some(),
                thumb: a.thumb.clone().unwrap_or_default(),
                is_file: a.thumb.is_none(),
                name: a.name.as_str().into(),
            })
            .collect();
        self.attachments.set_vec(entries);
    }

    /// Send the composer: pictures (scaled if large) and other files go with it.
    pub fn send(&mut self, text: &str) {
        self.completions_clear();
        let Some(engine) = self.engine.clone() else { return };
        if self.attached.is_empty() {
            engine.send(Command::Send(text.to_string()));
            return;
        }
        let attached: Vec<Attached> = self.attached.drain(..).collect();
        self.show_attachments();
        // What was just sent shows at once, before the gateway's copy can be fetched.
        for a in &attached {
            if let Some(thumb) = a.is_image().then(|| decode_scaled(&a.bytes, 1024)).flatten() {
                self.media.insert(a.name.clone(), super::Media::Ready(thumb));
            }
        }
        let text = text.to_string();
        // Only the bytes cross to the worker (an interface image cannot).
        let parts: Vec<(bool, String, String, Vec<u8>)> = attached.into_iter().map(|a| (a.is_image(), a.name, a.mime, a.bytes)).collect();
        std::thread::spawn(move || {
            let mut images = Vec::new();
            let mut files = Vec::new();
            let mut failed = Vec::new();
            for (picture, name, mime, bytes) in parts {
                if picture {
                    match prepare_upload(&name, &mime, bytes) {
                        Ok(upload) => images.push(upload),
                        Err(error) => failed.push(format!("{name}: {error}")),
                    }
                } else {
                    files.push(Upload { name, bytes });
                }
            }
            if !failed.is_empty() {
                let message = failed.join("\n");
                let _ = slint::invoke_from_event_loop(move || crate::with_ui(|ui| ui.show_toast(&message)));
            }
            if images.is_empty() && files.is_empty() && text.trim().is_empty() {
                return;
            }
            engine.send(Command::SendWithImages { text, images, files });
        });
    }

    // ---- `/` commands ----

    pub fn draft_edited(&mut self, draft: &str) {
        if !wants_completion(draft) {
            self.completions_clear();
            return;
        }
        let draft = draft.to_string();
        let weak = self.window.clone();
        self.complete_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(120), move || {
            let still = weak.upgrade().is_some_and(|w| w.global::<App>().get_draft() == draft.as_str());
            if still {
                crate::with_ui(|ui| {
                    if let Some(engine) = &ui.engine {
                        engine.send(Command::CompleteSlash(draft.clone()));
                    }
                });
            }
        });
    }

    fn completions_clear(&mut self) {
        self.complete_timer.stop();
        self.completion_items.clear();
        if self.completions.row_count() > 0 {
            self.completions.set_vec(Vec::new());
        }
    }

    pub fn show_completions(&mut self, text: String, items: Vec<Completion>, replace_from: usize) {
        let Some(window) = self.window.upgrade() else { return };
        if window.global::<App>().get_draft() != text.as_str() || !wants_completion(&text) {
            return;
        }
        let entries: Vec<CompletionEntry> =
            items.iter().take(6).map(|c| CompletionEntry { display: c.display.as_str().into(), meta: c.meta.as_str().into() }).collect();
        self.completions.set_vec(entries);
        self.completion_items = items.into_iter().take(6).collect();
        self.completion_from = replace_from;
    }

    pub fn pick_completion(&mut self, index: usize) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(item) = self.completion_items.get(index).cloned() else { return };
        let app = window.global::<App>();
        let draft = app.get_draft().to_string();
        let from = self.completion_from.min(draft.len());
        let head = if draft.is_char_boundary(from) { &draft[..from] } else { "" };
        let mut text = format!("{head}{}", item.text);
        if !text.ends_with(' ') {
            text.push(' ');
        }
        app.set_draft(text.into());
        self.completions_clear();
    }

    pub fn prefill(&mut self, text: &str) {
        let Some(window) = self.window.upgrade() else { return };
        window.global::<App>().set_draft(text.into());
        self.completions_clear();
    }

    // ---- copy, edit, retry ----

    fn item_index(&self, key: &str) -> Option<usize> {
        self.items.iter().position(|i| crate::transcript::item_key(i) == key)
    }

    pub fn copy_item(&mut self, key: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(k) = self.item_index(key) else { return };
        let item = &self.items[k];
        let text = if item.kind == ItemKind::User { editable_text(&item.text) } else { item.text.trim().to_string() };
        window.invoke_copy_text(text.into());
        let message = window.global::<Tr>().get_copied();
        self.show_toast(&message);
    }

    pub fn begin_edit(&mut self, key: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(k) = self.item_index(key) else { return };
        if self.items[k].kind != ItemKind::User {
            return;
        }
        let app = window.global::<App>();
        // An edit replaces the words; files cannot be added to an earlier message.
        self.attached.clear();
        self.show_attachments();
        self.completions_clear();
        self.editing = Some(k);
        app.set_editing(true);
        app.set_draft(editable_text(&self.items[k].text).into());
    }

    pub fn cancel_edit(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        self.editing = None;
        app.set_editing(false);
        app.set_draft(SharedString::new());
    }

    pub fn send_edit(&mut self, text: &str) {
        let Some(window) = self.window.upgrade() else { return };
        window.global::<App>().set_editing(false);
        let Some(index) = self.editing.take() else {
            self.send(text);
            return;
        };
        self.completions_clear();
        if let Some(engine) = &self.engine {
            engine.send(Command::Edit { index, text: text.to_string() });
        }
    }

    pub fn retry(&mut self) {
        if let Some(engine) = &self.engine {
            engine.send(Command::Retry);
        }
    }

    // ---- reasoning (the webapp's reasoning pill and menu) ----

    /// The menu for the open conversation's model: Thinking, Fast, and its effort levels.
    pub fn show_efforts(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let zh = self.zh();
        let caps = self.model_providers.iter().filter(|p| p.models.contains(&self.model)).find_map(|p| p.caps.get(&self.model).cloned()).unwrap_or_default();
        let effort = if self.reasoning.is_empty() { DEFAULT_EFFORT.to_string() } else { self.reasoning.to_lowercase() };
        let thinking = !matches!(effort.as_str(), "none" | "false" | "disabled");
        let choices = effort_choices(&caps.efforts);
        // A level the model does not list (the unset default) marks nothing rather than lying.
        let entries: Vec<EffortEntry> = choices
            .iter()
            .map(|level| EffortEntry { id: (*level).into(), label: effort_word(level, zh).into(), current: thinking && effort == *level })
            .collect();
        self.efforts.set_vec(entries);
        app.set_reasoning_visible(caps.reasoning);
        app.set_reasoning_label(effort_short(&effort).into());
        app.set_thinking_toggle(caps.reasoning && caps.can_disable);
        app.set_thinking_on(thinking);
        app.set_fast_visible(caps.fast);
        app.set_fast_on(self.fast);
        app.set_effort_model(hermes_core::protocol::model_label(&self.model).into());
    }

    pub fn pick_effort(&mut self, effort: &str) {
        self.reasoning = effort.to_string();
        self.show_efforts();
        if let Some(engine) = &self.engine {
            engine.send(Command::SetReasoning(effort.to_string()));
        }
    }

    /// Thinking off sends `none`; on again restores the level (or the default).
    pub fn set_thinking(&mut self, on: bool) {
        let effort = if on {
            let last = self.last_effort.clone();
            if last.is_empty() {
                DEFAULT_EFFORT.to_string()
            } else {
                last
            }
        } else {
            let current = if self.reasoning.is_empty() { DEFAULT_EFFORT.to_string() } else { self.reasoning.clone() };
            if !matches!(current.as_str(), "none" | "false" | "disabled") {
                self.last_effort = current;
            }
            "none".to_string()
        };
        self.pick_effort(&effort);
    }

    pub fn set_fast(&mut self, on: bool) {
        self.fast = on;
        self.show_efforts();
        if let Some(engine) = &self.engine {
            engine.send(Command::SetFast(on));
        }
    }

    // ---- when the app is not on screen ----

    pub fn turn_finished(&mut self, title: &str, text: &str) {
        if !platform::in_background() {
            return;
        }
        let zh = self.zh();
        let title = if title.is_empty() { if zh { "Hermes 已回覆" } else { "Hermes replied" }.to_string() } else { title.to_string() };
        if let Err(error) = platform::notify(&title, text) {
            eprintln!("hermes-mobile: notification: {error}");
        }
    }

    /// Back on screen: reconnect now rather than after the backoff, and refresh the list.
    pub fn came_back(&mut self) {
        if let Some(engine) = &self.engine {
            engine.send(Command::Reconnect);
            engine.send(Command::RefreshSessions);
        }
    }

    /// Ask once, the first time the app is online, whether it may post notifications.
    pub fn online(&mut self) {
        if !self.asked_notifications && self.engine.is_some() {
            self.asked_notifications = true;
            platform::ask_for_notifications();
        }
    }

    /// Start the composer over (demo scenes switch between canned screens).
    pub fn reset_compose(&mut self) {
        self.attached.clear();
        self.show_attachments();
        self.completions_clear();
        self.editing = None;
        if let Some(window) = self.window.upgrade() {
            let app = window.global::<App>();
            app.set_editing(false);
            app.set_draft(SharedString::new());
        }
    }

    /// The media demo: both pictures already fetched.
    pub fn demo_media(&mut self) {
        let avatar = decode_scaled(include_bytes!("../../assets/brand/icon.png"), 1024);
        let logo = image::RgbImage::from_fn(320, 200, |x, y| image::Rgb([(30 + x / 4) as u8, (40 + y / 3) as u8, 160]));
        let mut png = Vec::new();
        let _ = image::DynamicImage::ImageRgb8(logo).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png);
        if let Some(avatar) = avatar {
            self.media.insert("/home/ubuntu/.hermes/assets/avatar.png".into(), super::Media::Ready(avatar));
        }
        if let Some(logo) = decode_scaled(&png, 1024) {
            self.media.insert("/home/ubuntu/.hermes/uploads/IMG_2400.png".into(), super::Media::Ready(logo));
        }
        self.render();
    }

    /// Demo scenes: two pictures and a document waiting to be sent.
    pub fn demo_attachments(&mut self) {
        for (k, (r, g, b)) in [(0x2bu8, 0x4cu8, 0x7eu8), (0xe0, 0x8e, 0x45)].into_iter().enumerate() {
            let img = image::RgbImage::from_fn(96, 96, |x, y| {
                let shade = ((x + y) as f32 / 192.0 * 70.0) as u8;
                image::Rgb([r.saturating_add(shade), g.saturating_add(shade / 2), b])
            });
            let mut png = Vec::new();
            let _ = image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png);
            self.attach(format!("IMG_{:04}.png", 2400 + k), "image/png".into(), png);
        }
        self.attach("q4-checklist.md".into(), "text/markdown".into(), b"# Q4 checklist\n".to_vec());
    }
}

/// A type from a name's extension, for a provider that did not say.
pub fn guess_mime(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("md" | "markdown") => "text/markdown",
        Some("txt" | "log") => "text/plain",
        Some("pdf") => "application/pdf",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_lines_are_not_edited() {
        assert_eq!(editable_text("[image: a.jpg]\n[image: b.png]\nWhat is this?"), "What is this?");
        assert_eq!(editable_text("plain"), "plain");
    }

    #[test]
    fn only_a_bare_command_is_completed() {
        assert!(wants_completion("/mo"));
        assert!(!wants_completion("/model x"));
        assert!(!wants_completion("hello"));
    }

    #[test]
    fn effort_levels_follow_the_webapp() {
        assert_eq!(effort_short("medium"), "Med");
        assert_eq!(effort_short("none"), "Off");
        assert_eq!(effort_word("xhigh", true), "極高");
        assert_eq!(effort_word("xhigh", false), "Extra High");
        assert_eq!(effort_choices(&[]).len(), 7);
        assert_eq!(effort_choices(&["high".into(), "low".into()]), vec!["low", "high"]);
        assert_eq!(guess_mime("a.JPG"), "image/jpeg");
    }

    #[test]
    fn large_photos_are_scaled_to_jpeg() {
        let img = image::RgbImage::from_pixel(3000, 1000, image::Rgb([200, 10, 10]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let upload = prepare_upload("big.png", "image/png", png).unwrap();
        assert_eq!(upload.name, "big.jpg");
        let back = image::load_from_memory(&upload.bytes).unwrap();
        assert_eq!((back.width(), back.height()), (2048, 683));

        let small = image::RgbImage::from_pixel(10, 10, image::Rgb([1, 2, 3]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(small).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let kept = prepare_upload("s.png", "image/png", png.clone()).unwrap();
        assert_eq!(kept.bytes, png);
    }
}
