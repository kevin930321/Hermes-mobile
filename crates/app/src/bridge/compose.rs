//! Composing a message: photos to attach, `/` command suggestions, editing an earlier message,
//! copying, the reasoning level, and saying a turn finished while the app is not on screen.

use super::Ui;
use crate::{platform, App, AttachmentEntry, CompletionEntry, EffortEntry, GalleryEntry, Tr};
use hermes_core::protocol::{effort_label, Completion};
use hermes_core::{Command, ItemKind, Upload};
use slint::{ComponentHandle, Model, SharedPixelBuffer, SharedString};
use std::time::Duration;

/// How many of the newest photos the picker shows.
const GALLERY_SIZE: usize = 120;
/// At most this many photos go with one message.
const MAX_ATTACHMENTS: usize = 6;
/// Larger photos are scaled down before they are sent.
const MAX_SIDE: u32 = 2048;
const MAX_BYTES: usize = 3 * 1024 * 1024;

/// Other files: how many go with one message, and how large each may be.
const MAX_FILES: usize = 10;
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// A folder of the phone: folders first, then files with their size; hidden entries left out.
fn list_device_dir(path: &std::path::Path) -> Result<Vec<crate::FsEntry>, String> {
    let mut entries: Vec<(bool, String, crate::FsEntry)> = std::fs::read_dir(path)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                return None;
            }
            let meta = e.metadata().ok()?;
            let is_dir = meta.is_dir();
            let detail = if is_dir { String::new() } else { size_label(meta.len()) };
            let entry = crate::FsEntry {
                name: name.as_str().into(),
                path: e.path().to_string_lossy().to_string().into(),
                is_dir,
                detail: detail.into(),
                selected: false,
            };
            Some((!is_dir, name.to_lowercase(), entry))
        })
        .collect();
    entries.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    Ok(entries.into_iter().map(|(_, _, e)| e).collect())
}

/// A file size as a list shows it.
pub fn size_label(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1} MB", b as f64 / 1_048_576.0),
        b if b >= 1024 => format!("{} KB", (b as f64 / 1024.0).round() as u64),
        b => format!("{b} B"),
    }
}

/// Reasoning levels offered when the model does not list its own.
const DEFAULT_EFFORTS: [&str; 3] = ["low", "medium", "high"];

type Thumb = SharedPixelBuffer<slint::Rgba8Pixel>;

/// A thumbnail decoded off the UI thread: pixels the UI thread turns into an image.
fn thumb_pixels(bytes: &[u8]) -> Option<Thumb> {
    let decoded = image::load_from_memory(bytes).ok()?.thumbnail(320, 320).to_rgba8();
    let (w, h) = decoded.dimensions();
    Some(SharedPixelBuffer::clone_from_slice(decoded.as_raw(), w, h))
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

/// The interface word for a reasoning level.
pub fn effort_word(effort: &str, zh: bool) -> String {
    if !zh {
        return effort_label(effort);
    }
    match effort {
        "" => "自動".into(),
        "none" | "false" | "disabled" => "關閉".into(),
        "minimal" => "極低".into(),
        "low" => "低".into(),
        "medium" => "中".into(),
        "high" => "高".into(),
        "xhigh" => "極高".into(),
        "max" => "最高".into(),
        other => effort_label(other),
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
    // ---- photos ----

    /// Open the picker: the library if it may be read, otherwise the ask for it.
    pub fn open_gallery(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        app.set_overlay(7);
        if self.demo_gallery {
            return;
        }
        if !platform::photos_allowed() {
            if cfg!(target_os = "android") {
                app.set_gallery_state(2);
            } else {
                app.set_gallery_state(3);
                app.set_gallery_message("The photo library is only available on Android.".into());
            }
            return;
        }
        self.load_gallery();
    }

    /// Ask for the photo library, then load it as soon as the person allows it.
    pub fn ask_photos(&mut self) {
        platform::ask_for_photos();
        let mut tries = 0;
        self.gallery_timer.start(slint::TimerMode::Repeated, Duration::from_millis(400), move || {
            tries += 1;
            let allowed = platform::photos_allowed();
            if allowed || tries > 150 {
                crate::with_ui(|ui| {
                    ui.gallery_timer.stop();
                    if allowed {
                        ui.load_gallery();
                    }
                });
            }
        });
    }

    fn load_gallery(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        self.gallery_generation += 1;
        let generation = self.gallery_generation;
        if self.gallery.row_count() == 0 {
            app.set_gallery_state(0);
        }
        std::thread::spawn(move || {
            let photos = match platform::recent_photos(GALLERY_SIZE) {
                Ok(photos) => photos,
                Err(error) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        crate::with_ui(|ui| ui.gallery_failed(generation, error));
                    });
                    return;
                }
            };
            let listed = photos.clone();
            let _ = slint::invoke_from_event_loop(move || crate::with_ui(|ui| ui.gallery_listed(generation, listed)));
            for photo in photos {
                let Some(pixels) = platform::photo_thumbnail(photo.id).ok().and_then(|b| thumb_pixels(&b)) else { continue };
                let id = photo.id;
                let sent = slint::invoke_from_event_loop(move || crate::with_ui(|ui| ui.gallery_thumb(generation, id, pixels)));
                if sent.is_err() {
                    return;
                }
            }
        });
    }

    fn gallery_failed(&mut self, generation: u64, error: String) {
        if generation != self.gallery_generation {
            return;
        }
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        app.set_gallery_state(3);
        app.set_gallery_message(error.into());
    }

    fn gallery_listed(&mut self, generation: u64, photos: Vec<platform::Photo>) {
        if generation != self.gallery_generation {
            return;
        }
        let Some(window) = self.window.upgrade() else { return };
        let old: std::collections::HashMap<String, GalleryEntry> =
            (0..self.gallery.row_count()).filter_map(|k| self.gallery.row_data(k)).map(|e| (e.id.to_string(), e)).collect();
        let entries: Vec<GalleryEntry> = photos
            .iter()
            .map(|p| {
                let id = p.id.to_string();
                let selected = self.picked.iter().any(|(q, _)| q.id == p.id);
                match old.get(&id) {
                    Some(e) => GalleryEntry { selected, ..e.clone() },
                    None => GalleryEntry { id: id.into(), thumb: Default::default(), has_thumb: false, selected },
                }
            })
            .collect();
        self.gallery.set_vec(entries);
        self.photos = photos;
        window.global::<App>().set_gallery_state(1);
    }

    fn gallery_thumb(&mut self, generation: u64, id: i64, pixels: Thumb) {
        if generation != self.gallery_generation {
            return;
        }
        let key = id.to_string();
        let image = slint::Image::from_rgba8(pixels);
        if let Some(k) = (0..self.gallery.row_count()).find(|&k| self.gallery.row_data(k).is_some_and(|e| e.id == key.as_str())) {
            let mut entry = self.gallery.row_data(k).unwrap();
            entry.thumb = image.clone();
            entry.has_thumb = true;
            self.gallery.set_row_data(k, entry);
        }
        if let Some((_, thumb)) = self.picked.iter_mut().find(|(p, _)| p.id == id) {
            *thumb = Some(image);
            self.show_attachments();
        }
    }

    /// Pick or unpick a photo in the picker.
    pub fn toggle_photo(&mut self, id: &str) {
        let Ok(number) = id.parse::<i64>() else { return };
        if let Some(at) = self.picked.iter().position(|(p, _)| p.id == number) {
            self.picked.remove(at);
        } else {
            if self.picked.len() >= MAX_ATTACHMENTS {
                let zh = self.zh();
                self.show_toast(&if zh {
                    format!("一則訊息最多附加 {MAX_ATTACHMENTS} 張相片")
                } else {
                    format!("Up to {MAX_ATTACHMENTS} photos per message")
                });
                return;
            }
            let Some(photo) = self.photos.iter().find(|p| p.id == number).cloned() else { return };
            let thumb = (0..self.gallery.row_count()).filter_map(|k| self.gallery.row_data(k)).find(|e| e.id == id && e.has_thumb).map(|e| e.thumb);
            self.picked.push((photo, thumb));
        }
        for k in 0..self.gallery.row_count() {
            if let Some(mut entry) = self.gallery.row_data(k) {
                let selected = self.picked.iter().any(|(p, _)| p.id.to_string() == entry.id.as_str());
                if entry.selected != selected {
                    entry.selected = selected;
                    self.gallery.set_row_data(k, entry);
                }
            }
        }
        self.show_attachments();
    }

    pub fn remove_attachment(&mut self, id: &str) {
        if let Some(path) = id.strip_prefix("f:") {
            self.picked_files.retain(|p| p.to_string_lossy() != path);
            self.show_attachments();
            self.mark_device_selection();
            return;
        }
        if self.picked.iter().any(|(p, _)| p.id.to_string() == id) {
            self.toggle_photo(id);
        }
    }

    pub(super) fn show_attachments(&mut self) {
        let mut entries: Vec<AttachmentEntry> = self
            .picked
            .iter()
            .map(|(p, thumb)| AttachmentEntry {
                id: p.id.to_string().into(),
                has_thumb: thumb.is_some(),
                thumb: thumb.clone().unwrap_or_default(),
                is_file: false,
                name: p.name.as_str().into(),
            })
            .collect();
        entries.extend(self.picked_files.iter().map(|path| AttachmentEntry {
            id: format!("f:{}", path.to_string_lossy()).into(),
            has_thumb: false,
            thumb: Default::default(),
            is_file: true,
            name: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().into(),
        }));
        self.attachments.set_vec(entries);
    }

    // ---- the phone's own files ----

    /// Show a folder of the phone in the picker's Files tab (`""`: where the last one was).
    pub fn device_open(&mut self, path: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        if !platform::files_allowed() {
            app.set_device_state(2);
            return;
        }
        let path = if path.is_empty() {
            if self.device_path.as_os_str().is_empty() {
                platform::files_root()
            } else {
                self.device_path.clone()
            }
        } else {
            std::path::PathBuf::from(path)
        };
        match list_device_dir(&path) {
            Ok(entries) => {
                self.device_path = path.clone();
                self.device_entries.set_vec(entries);
                self.mark_device_selection();
                app.set_device_path(path.to_string_lossy().to_string().into());
                app.set_device_can_up(path != platform::files_root() && path.parent().is_some());
                app.set_device_state(1);
            }
            Err(error) => {
                app.set_device_message(error.into());
                app.set_device_state(3);
            }
        }
    }

    pub fn device_up(&mut self) {
        if let Some(parent) = self.device_path.parent().map(|p| p.to_path_buf()) {
            self.device_open(&parent.to_string_lossy());
        }
    }

    pub fn device_toggle(&mut self, path: &str) {
        let path = std::path::PathBuf::from(path);
        if let Some(at) = self.picked_files.iter().position(|p| *p == path) {
            self.picked_files.remove(at);
        } else {
            let zh = self.zh();
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if size > MAX_FILE_BYTES {
                self.show_toast(if zh { "檔案太大（上限 20 MB）" } else { "That file is too large (20 MB at most)" });
                return;
            }
            if self.picked_files.len() >= MAX_FILES {
                self.show_toast(&if zh { format!("一則訊息最多附加 {MAX_FILES} 個檔案") } else { format!("Up to {MAX_FILES} files per message") });
                return;
            }
            self.picked_files.push(path);
        }
        self.mark_device_selection();
        self.show_attachments();
    }

    fn mark_device_selection(&mut self) {
        for k in 0..self.device_entries.row_count() {
            if let Some(mut entry) = self.device_entries.row_data(k) {
                let selected = self.picked_files.iter().any(|p| p.to_string_lossy() == entry.path.as_str());
                if entry.selected != selected {
                    entry.selected = selected;
                    self.device_entries.set_row_data(k, entry);
                }
            }
        }
    }

    /// Ask for file access, then show the files once it is given (the person comes back from
    /// the system's settings page).
    pub fn ask_files(&mut self) {
        platform::ask_for_files();
        let mut tries = 0;
        self.files_timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
            tries += 1;
            let allowed = platform::files_allowed();
            if allowed || tries > 240 {
                crate::with_ui(|ui| {
                    ui.files_timer.stop();
                    if allowed {
                        ui.device_open("");
                    }
                });
            }
        });
    }

    /// Send the composer: with the picked photos, read and scaled off the UI thread.
    pub fn send(&mut self, text: &str) {
        self.completions_clear();
        let Some(engine) = self.engine.clone() else { return };
        if self.picked.is_empty() && self.picked_files.is_empty() {
            engine.send(Command::Send(text.to_string()));
            return;
        }
        let picked: Vec<platform::Photo> = self.picked.drain(..).map(|(p, _)| p).collect();
        let picked_files: Vec<std::path::PathBuf> = self.picked_files.drain(..).collect();
        self.show_attachments();
        self.mark_device_selection();
        for k in 0..self.gallery.row_count() {
            if let Some(mut entry) = self.gallery.row_data(k).filter(|e| e.selected) {
                entry.selected = false;
                self.gallery.set_row_data(k, entry);
            }
        }
        let text = text.to_string();
        std::thread::spawn(move || {
            let mut images = Vec::new();
            let mut failed = Vec::new();
            for photo in picked {
                match platform::read_photo(photo.id).and_then(|bytes| prepare_upload(&photo.name, &photo.mime, bytes)) {
                    Ok(upload) => images.push(upload),
                    Err(error) => failed.push(format!("{}: {error}", photo.name)),
                }
            }
            let mut files = Vec::new();
            for path in picked_files {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
                match std::fs::read(&path) {
                    Ok(bytes) => files.push(Upload { name, bytes }),
                    Err(error) => failed.push(format!("{name}: {error}")),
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
        // An edit replaces the words; photos cannot be added to an earlier message.
        self.picked.clear();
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

    // ---- reasoning ----

    /// The reasoning levels the open conversation's model offers.
    pub fn show_efforts(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let zh = self.zh();
        let declared =
            self.model_providers.iter().filter(|p| p.models.contains(&self.model)).find_map(|p| p.efforts.get(&self.model)).filter(|e| !e.is_empty()).cloned();
        let levels: Vec<String> = declared.unwrap_or_else(|| DEFAULT_EFFORTS.iter().map(|s| s.to_string()).collect());
        let mut entries = vec![EffortEntry { id: SharedString::new(), label: effort_word("", zh).into(), current: self.reasoning.is_empty() }];
        for level in &levels {
            entries.push(EffortEntry { id: level.as_str().into(), label: effort_word(level, zh).into(), current: *level == self.reasoning });
        }
        if !self.reasoning.is_empty() && !levels.contains(&self.reasoning) {
            entries.push(EffortEntry { id: self.reasoning.as_str().into(), label: effort_word(&self.reasoning, zh).into(), current: true });
        }
        self.efforts.set_vec(entries);
        app.set_reasoning_label(effort_word(&self.reasoning, zh).into());
    }

    pub fn pick_effort(&mut self, effort: &str) {
        self.reasoning = effort.to_string();
        self.show_efforts();
        if let Some(engine) = &self.engine {
            engine.send(Command::SetReasoning(effort.to_string()));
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
        self.picked.clear();
        self.picked_files.clear();
        self.show_attachments();
        self.completions_clear();
        self.editing = None;
        if let Some(window) = self.window.upgrade() {
            let app = window.global::<App>();
            app.set_editing(false);
            app.set_draft(SharedString::new());
        }
    }

    /// Demo scenes: a picker full of generated swatches, and photos already attached.
    pub fn demo_photos(&mut self, attach: usize) {
        let Some(window) = self.window.upgrade() else { return };
        self.demo_gallery = true;
        let colors: [(u8, u8, u8); 6] =
            [(0x2b, 0x4c, 0x7e), (0xe0, 0x8e, 0x45), (0x5f, 0x9e, 0x6e), (0xb0, 0x4a, 0x5a), (0x8a, 0x6f, 0xc4), (0x3a, 0x8f, 0xb7)];
        let mut entries = Vec::new();
        self.photos.clear();
        self.picked.clear();
        for k in 0..18usize {
            let (r, g, b) = colors[k % colors.len()];
            let mut pixels = Thumb::new(96, 96);
            for (n, px) in pixels.make_mut_slice().iter_mut().enumerate() {
                let (x, y) = ((n % 96) as u32, (n / 96) as u32);
                let shade = ((x + y) as f32 / 192.0 * 70.0) as u8;
                *px = slint::Rgba8Pixel { r: r.saturating_add(shade), g: g.saturating_add(shade / 2), b, a: 255 };
            }
            let image = slint::Image::from_rgba8(pixels);
            let photo = platform::Photo { id: k as i64 + 1, name: format!("IMG_{:04}.jpg", 2400 + k), mime: "image/jpeg".into() };
            let selected = k < attach;
            if selected {
                self.picked.push((photo.clone(), Some(image.clone())));
            }
            entries.push(GalleryEntry { id: photo.id.to_string().into(), thumb: image, has_thumb: true, selected });
            self.photos.push(photo);
        }
        self.gallery.set_vec(entries);
        self.show_attachments();
        window.global::<App>().set_gallery_state(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_as_people_write_them() {
        assert_eq!(size_label(900), "900 B");
        assert_eq!(size_label(15_360), "15 KB");
        assert_eq!(size_label(3 * 1024 * 1024), "3.0 MB");
    }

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
    fn effort_words() {
        assert_eq!(effort_word("medium", false), "Med");
        assert_eq!(effort_word("medium", true), "中");
        assert_eq!(effort_word("", true), "自動");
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
