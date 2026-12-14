//! Files on the gateway's machine that the conversation points at: a reply's `MEDIA:` files and
//! the files a message carried. Opened in the app (text rendered, pictures shown) or saved to
//! the phone's Download folder.

use super::Ui;
use crate::transcript::{rows_for, Shape};
use crate::{platform, App, Row, Tr};
use hermes_core::model::file_name;
use hermes_core::{Command, Item, ItemKind, ToolStatus};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

/// The most text a preview lays out.
const PREVIEW_MAX: usize = 1024 * 1024;

/// What a preview does with a file, by its name and type.
#[derive(Debug, PartialEq)]
pub enum Shown {
    Markdown,
    /// Code or plain text, with the language a code block names.
    Text(String),
    Image,
    Nothing,
}

pub fn shown_as(name: &str, mime: &str) -> Shown {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "md" | "markdown" | "mdx" => Shown::Markdown,
        "png" | "jpg" | "jpeg" | "webp" | "gif" => Shown::Image,
        "txt" | "log" | "csv" | "tsv" | "json" | "jsonl" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf" | "xml" | "html" | "css" | "js" | "ts" | "tsx"
        | "jsx" | "py" | "rs" | "go" | "java" | "kt" | "c" | "h" | "cpp" | "hpp" | "sh" | "bash" | "zsh" | "sql" | "rb" | "php" | "swift" | "env" | "diff"
        | "patch" | "" => Shown::Text(ext),
        _ if mime.starts_with("image/") && !mime.contains("svg") => Shown::Image,
        _ if mime.starts_with("text/") || mime.contains("json") || mime.contains("xml") => Shown::Text(ext),
        _ => Shown::Nothing,
    }
}

/// A file's text laid out the way a reply is.
fn text_rows(text: &str, shown: &Shown, zh: bool) -> Vec<Row> {
    let body = match shown {
        Shown::Markdown => text.to_string(),
        Shown::Text(lang) => {
            let lang = if lang.is_empty() || lang == "txt" || lang == "log" { "" } else { lang.as_str() };
            format!("```{lang}\n{}\n```", text.trim_end())
        }
        _ => String::new(),
    };
    let item = Item {
        id: 0,
        kind: ItemKind::Assistant,
        text: body,
        title: String::new(),
        detail: String::new(),
        status: ToolStatus::Done,
        streaming: false,
        tool_id: String::new(),
        duration: None,
        timestamp: 0.0,
        row_id: None,
        attachments: Vec::new(),
    };
    rows_for(&item, Shape { first: true, lead: None, open: false, nested: false, zh })
}

impl Ui {
    pub fn open_file(&mut self, path: &str) {
        let Some(window) = self.window.upgrade() else { return };
        // Only a file on the gateway's machine can be opened (a just-sent photo has no path yet).
        if !(path.starts_with('/') || path.starts_with("~/") || path.starts_with("file:")) {
            return;
        }
        let app = window.global::<App>();
        app.set_preview_title(file_name(path).into());
        app.set_preview_path(path.into());
        app.set_preview_state(0);
        app.set_preview_editable(false);
        app.set_preview_rows(ModelRc::from(std::rc::Rc::new(VecModel::<Row>::default())));
        app.set_overlay(10);
        self.previewing = path.to_string();
        if let Some(engine) = &self.engine {
            engine.send(Command::FetchFile { path: path.to_string(), download: false });
        }
    }

    pub fn download_file(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        let zh = self.zh();
        self.show_toast(if zh { "下載中…" } else { "Downloading…" });
        if let Some(engine) = &self.engine {
            engine.send(Command::FetchFile { path: path.to_string(), download: true });
        }
    }

    /// A file the engine read: saved, or shown in the open preview.
    pub fn file_arrived(&mut self, path: String, name: String, mime: String, bytes: Vec<u8>, download: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let zh = self.zh();
        // A picture the conversation shows inline.
        if !download && matches!(self.media.get(&path), Some(super::Media::Loading)) {
            let shown = super::compose::decode_scaled(&bytes, 1024).map(super::Media::Ready).unwrap_or(super::Media::Failed);
            self.media.insert(path.clone(), shown);
            self.render();
        }
        if download {
            match platform::save_download(&name, &mime, &bytes) {
                Ok(place) => self.show_toast(&if zh { format!("已儲存到 {place}") } else { format!("Saved to {place}") }),
                Err(error) => self.show_toast(&if zh { format!("無法儲存：{error}") } else { format!("Could not save: {error}") }),
            }
            return;
        }
        let app = window.global::<App>();
        if self.previewing != path || app.get_overlay() != 10 {
            return;
        }
        let shown = shown_as(&name, &mime);
        let nothing = |message: &str| {
            app.set_preview_message(SharedString::from(message));
            app.set_preview_state(3);
        };
        match shown {
            Shown::Image => match super::decode_full_image(&bytes) {
                Some(image) => {
                    app.set_preview_image(image);
                    app.set_preview_state(2);
                }
                None => nothing(if zh { "無法顯示這張圖片。" } else { "This picture could not be shown." }),
            },
            Shown::Markdown | Shown::Text(_) => match std::str::from_utf8(&bytes) {
                Ok(text) => {
                    let mut text = text.to_string();
                    let cut = text.len() > PREVIEW_MAX;
                    if cut {
                        let mut at = PREVIEW_MAX;
                        while !text.is_char_boundary(at) {
                            at -= 1;
                        }
                        text.truncate(at);
                    }
                    let mut rows = text_rows(&text, &shown, zh);
                    if cut {
                        rows.extend(text_rows(
                            if zh {
                                "_（檔案太長，只顯示開頭；下載可看全文）_"
                            } else {
                                "_(The file is long: only its start is shown. Download it for the rest.)_"
                            },
                            &Shown::Markdown,
                            zh,
                        ));
                    }
                    app.set_preview_rows(ModelRc::from(std::rc::Rc::new(VecModel::from(rows))));
                    app.set_preview_state(1);
                    app.set_preview_editable(!cut);
                }
                Err(_) => nothing(&window.global::<Tr>().get_no_preview()),
            },
            Shown::Nothing => nothing(&window.global::<Tr>().get_no_preview()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_shown_by_their_kind() {
        assert_eq!(shown_as("report.md", "text/markdown"), Shown::Markdown);
        assert_eq!(shown_as("main.rs", "application/octet-stream"), Shown::Text("rs".into()));
        assert_eq!(shown_as("photo.JPG", ""), Shown::Image);
        assert_eq!(shown_as("data.bin", "text/plain"), Shown::Text("bin".into()));
        assert_eq!(shown_as("deck.pdf", "application/pdf"), Shown::Nothing);
    }
}
