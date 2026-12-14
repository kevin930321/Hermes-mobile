//! The agent's pages and the right panel: skills, memory and identity files, config.yaml, and
//! the working folder's files on the gateway's machine. Every request is a [`Command::Api`];
//! its answer comes back as JSON in [`Ui::api_answered`].

use super::Ui;
use crate::{App, FsEntry, SkillEntry};
use hermes_core::model::file_name;
use hermes_core::{Api, Command};
use serde_json::Value;
use slint::{ComponentHandle, Model, SharedString};

/// What the editor sheet saves to.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum EditorTarget {
    #[default]
    None,
    Skill {
        name: String,
        create: bool,
    },
    File {
        path: String,
    },
}

/// One skill as the list shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub category: String,
    pub enabled: bool,
    pub provenance: String,
}

pub fn parse_skills(v: &Value) -> Vec<Skill> {
    let list = v.as_array().or_else(|| v.get("skills").and_then(Value::as_array)).cloned().unwrap_or_default();
    let text = |s: &Value, k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let mut skills: Vec<Skill> = list
        .iter()
        .filter_map(|s| {
            let name = text(s, "name");
            (!name.is_empty()).then(|| Skill {
                description: text(s, "description"),
                category: text(s, "category"),
                enabled: s.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                provenance: text(s, "provenance"),
                name,
            })
        })
        .collect();
    skills.sort_by(|a, b| a.category.to_lowercase().cmp(&b.category.to_lowercase()).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    skills
}

/// The skills a search keeps, each category headed once.
pub fn skill_rows(skills: &[Skill], query: &str) -> Vec<SkillEntry> {
    let query = query.trim().to_lowercase();
    let mut last: Option<String> = None;
    skills
        .iter()
        .filter(|s| {
            query.is_empty()
                || s.name.to_lowercase().contains(&query)
                || s.description.to_lowercase().contains(&query)
                || s.category.to_lowercase().contains(&query)
        })
        .map(|s| {
            let category = if s.category.is_empty() { "general".to_string() } else { s.category.clone() };
            let header = if last.as_deref() != Some(category.as_str()) {
                last = Some(category.clone());
                category.to_uppercase()
            } else {
                String::new()
            };
            SkillEntry {
                name: s.name.as_str().into(),
                description: s.description.as_str().into(),
                category: category.into(),
                enabled: s.enabled,
                provenance: s.provenance.as_str().into(),
                header: header.into(),
            }
        })
        .collect()
}

/// A folder listing (`/api/fs/list`).
pub fn parse_entries(v: &Value) -> Result<Vec<FsEntry>, String> {
    if let Some(error) = v.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        return Err(error.to_string());
    }
    Ok(v.get("entries")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|e| {
                    let name = e.get("name").and_then(Value::as_str)?.to_string();
                    let path = e.get("path").and_then(Value::as_str)?.to_string();
                    let is_dir = e.get("isDirectory").or_else(|| e.get("is_directory")).and_then(Value::as_bool).unwrap_or(false);
                    Some(FsEntry { name: name.into(), path: path.into(), is_dir, detail: SharedString::new(), selected: false })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// The folder above `path` (none at the top).
pub fn parent_of(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.rfind('/') {
        Some(0) => Some("/".into()),
        Some(at) => Some(trimmed[..at].to_string()),
        None => None,
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The agent's memory and identity files under its Hermes home.
pub fn memory_path(home: &str, tab: i32) -> String {
    let home = home.trim_end_matches('/');
    match tab {
        0 => format!("{home}/memories/MEMORY.md"),
        1 => format!("{home}/memories/USER.md"),
        _ => format!("{home}/SOUL.md"),
    }
}

const SKILL_TEMPLATE: &str = "---\nname: \ndescription: \n---\n\n# \n\n";

fn missing(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("not found") || m.contains("no such file") || m.contains("404")
}

impl Ui {
    fn api(&self, call: Api) {
        if let Some(engine) = &self.engine {
            engine.send(Command::Api(call));
        }
    }

    fn home(&self) -> String {
        self.agents.iter().find(|a| a.name == self.agent).map(|a| a.home.clone()).filter(|h| !h.is_empty()).unwrap_or_default()
    }

    pub fn show_page(&mut self, page: i32) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        app.set_page(page);
        match page {
            1 => self.load_skills(),
            2 => self.load_memory(app.get_memory_tab()),
            3 => self.load_config(),
            _ => {}
        }
    }

    // ---- skills ----

    pub fn load_skills(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        if self.skills_list.is_empty() {
            window.global::<App>().set_skills_state(0);
        }
        self.api(Api::Skills);
    }

    pub fn filter_skills(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let rows = skill_rows(&self.skills_list, &app.get_skills_query());
        self.skills.set_vec(rows);
        app.set_skills_on(self.skills_list.iter().filter(|s| s.enabled).count() as i32);
    }

    pub fn toggle_skill(&mut self, name: &str, enabled: bool) {
        if let Some(skill) = self.skills_list.iter_mut().find(|s| s.name == name) {
            skill.enabled = enabled;
        }
        self.filter_skills();
        self.api(Api::SkillToggle { name: name.to_string(), enabled });
    }

    pub fn open_skill(&mut self, name: &str) {
        self.open_editor(name, "SKILL.md", false, EditorTarget::Skill { name: name.to_string(), create: false });
        self.api(Api::SkillRead { name: name.to_string() });
    }

    pub fn new_skill(&mut self) {
        let zh = self.zh();
        self.open_editor(if zh { "新技能" } else { "New skill" }, "SKILL.md", true, EditorTarget::Skill { name: String::new(), create: true });
        if let Some(window) = self.window.upgrade() {
            let app = window.global::<App>();
            app.set_editor_text(SKILL_TEMPLATE.into());
            app.set_editor_busy(false);
        }
    }

    fn open_editor(&mut self, title: &str, subtitle: &str, naming: bool, target: EditorTarget) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        app.set_editor_title(title.into());
        app.set_editor_subtitle(subtitle.into());
        app.set_editor_naming(naming);
        app.set_editor_name(SharedString::new());
        app.set_editor_text(SharedString::new());
        app.set_editor_busy(true);
        app.set_overlay(12);
        self.editor_target = target;
    }

    pub fn save_editor(&mut self, name: &str, text: &str) {
        let Some(window) = self.window.upgrade() else { return };
        window.global::<App>().set_editor_busy(true);
        match self.editor_target.clone() {
            EditorTarget::Skill { name: existing, create } => {
                let name = if create { name.trim().to_string() } else { existing };
                let content = if create { fill_skill_name(text, &name) } else { text.to_string() };
                self.api(Api::SkillSave { name, content, create });
            }
            EditorTarget::File { path } => self.api(Api::WriteText { path, content: text.to_string() }),
            EditorTarget::None => window.global::<App>().set_overlay(0),
        }
    }

    // ---- memory and identity ----

    pub fn load_memory(&mut self, tab: i32) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let home = self.home();
        if home.is_empty() {
            app.set_memory_state(2);
            let zh = self.zh();
            app.set_memory_message(if zh { "不知道這個代理的 Hermes 資料夾在哪裡。" } else { "This agent's Hermes folder is not known." }.into());
            return;
        }
        let path = memory_path(&home, tab);
        app.set_memory_path(path.as_str().into());
        app.set_memory_state(0);
        self.api(Api::ReadText { path });
    }

    pub fn save_memory(&mut self, text: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let path = window.global::<App>().get_memory_path().to_string();
        if !path.is_empty() {
            self.api(Api::WriteText { path, content: text.to_string() });
        }
    }

    // ---- config.yaml ----

    pub fn load_config(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        window.global::<App>().set_config_state(0);
        self.api(Api::ConfigRead);
    }

    pub fn save_config(&mut self, text: &str) {
        self.api(Api::ConfigWrite { yaml: text.to_string() });
    }

    // ---- the working folder ----

    /// Open the panel on the conversation's folder (or the agent's default one).
    pub fn fs_refresh(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        if self.fs_path.is_empty() || (!self.cwd.is_empty() && self.fs_root != self.cwd) {
            if !self.cwd.is_empty() {
                self.fs_root = self.cwd.clone();
                self.fs_path = self.cwd.clone();
            } else {
                app.set_fs_state(0);
                self.api(Api::DefaultCwd);
                return;
            }
        }
        if self.fs_entries.row_count() == 0 {
            app.set_fs_state(0);
        }
        self.api(Api::ListDir { path: self.fs_path.clone() });
    }

    pub fn fs_open(&mut self, path: &str) {
        let Some(window) = self.window.upgrade() else { return };
        self.fs_path = path.to_string();
        window.global::<App>().set_fs_state(0);
        self.fs_entries.set_vec(Vec::new());
        self.api(Api::ListDir { path: path.to_string() });
    }

    pub fn fs_up(&mut self) {
        if let Some(parent) = parent_of(&self.fs_path) {
            self.fs_open(&parent);
        }
    }

    pub fn edit_file(&mut self, path: &str) {
        let name = file_name(path);
        self.open_editor(&name, path, false, EditorTarget::File { path: path.to_string() });
        self.api(Api::ReadText { path: path.to_string() });
    }

    pub fn attach_path(&mut self, path: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let reference = if path.contains(char::is_whitespace) { format!("@file:`{path}`") } else { format!("@file:{path}") };
        let draft = app.get_draft().to_string();
        let joined = if draft.trim().is_empty() { format!("{reference} ") } else { format!("{reference}\n\n{draft}") };
        app.set_draft(joined.into());
        app.set_page(0);
    }

    pub fn rename_item(&mut self, kind: i32, target: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() || name.contains('/') {
            return;
        }
        match kind {
            1 => self.api(Api::Rename { path: target.to_string(), name: name.to_string() }),
            3 => self.api(Api::Mkdir { path: join(target, name) }),
            _ => {}
        }
    }

    pub fn delete_item(&mut self, kind: i32, target: &str) {
        match kind {
            1 => self.api(Api::Delete { path: target.to_string() }),
            2 => {
                self.skills_list.retain(|s| s.name != target);
                self.filter_skills();
                self.api(Api::SkillDelete { name: target.to_string() });
            }
            _ => {}
        }
    }

    fn show_fs(&mut self, entries: Vec<FsEntry>) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        app.set_fs_path(self.fs_path.as_str().into());
        app.set_fs_name(file_name(&self.fs_path).into());
        app.set_fs_can_up(parent_of(&self.fs_path).is_some());
        self.fs_entries.set_vec(entries);
        app.set_fs_state(1);
    }

    // ---- answers ----

    pub fn api_answered(&mut self, call: Api, result: Result<Value, String>) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let zh = self.zh();
        let saved = window.global::<crate::Tr>().get_saved().to_string();
        match (call, result) {
            (Api::Skills, Ok(v)) => {
                self.skills_list = parse_skills(&v);
                self.filter_skills();
                app.set_skills_state(1);
            }
            (Api::Skills, Err(e)) => {
                app.set_skills_message(e.into());
                app.set_skills_state(2);
            }
            (Api::SkillToggle { name, enabled }, Err(e)) => {
                if let Some(skill) = self.skills_list.iter_mut().find(|s| s.name == name) {
                    skill.enabled = !enabled;
                }
                self.filter_skills();
                self.show_toast(&e);
            }
            (Api::SkillRead { name }, Ok(v)) => {
                if self.editor_target == (EditorTarget::Skill { name, create: false }) {
                    app.set_editor_text(v.get("content").and_then(Value::as_str).unwrap_or("").into());
                    app.set_editor_subtitle(v.get("path").and_then(Value::as_str).unwrap_or("SKILL.md").into());
                    app.set_editor_busy(false);
                }
            }
            (Api::SkillSave { .. }, Ok(v)) => {
                if v.get("success").and_then(Value::as_bool) == Some(false) {
                    app.set_editor_busy(false);
                    self.show_toast(v.get("error").and_then(Value::as_str).unwrap_or("The skill was not saved"));
                    return;
                }
                app.set_editor_busy(false);
                app.set_overlay(0);
                self.editor_target = EditorTarget::None;
                self.show_toast(&saved);
                self.load_skills();
            }
            (Api::SkillDelete { .. }, Ok(v)) => {
                if v.get("ok").and_then(Value::as_bool) == Some(false) {
                    self.show_toast(v.get("message").and_then(Value::as_str).unwrap_or("The skill was not deleted"));
                }
                self.load_skills();
            }
            (Api::SkillDelete { .. }, Err(e)) => {
                self.show_toast(&e);
                self.load_skills();
            }
            (Api::ReadText { path }, result) => {
                let text = result.as_ref().ok().and_then(|v| v.get("text").and_then(Value::as_str)).unwrap_or("").to_string();
                let binary = result.as_ref().ok().and_then(|v| v.get("binary").and_then(Value::as_bool)).unwrap_or(false);
                if app.get_memory_path() == path.as_str() && app.get_page() == 2 {
                    match &result {
                        Ok(_) => {
                            app.set_memory_text(text.as_str().into());
                            app.set_memory_state(1);
                        }
                        // A file not written yet starts empty.
                        Err(e) if missing(e) => {
                            app.set_memory_text(SharedString::new());
                            app.set_memory_state(1);
                        }
                        Err(e) => {
                            app.set_memory_message(e.as_str().into());
                            app.set_memory_state(2);
                        }
                    }
                }
                if self.editor_target == (EditorTarget::File { path: path.clone() }) {
                    match result {
                        Ok(_) if binary => {
                            app.set_overlay(0);
                            self.show_toast(if zh { "這是二進位檔，無法編輯" } else { "This is a binary file: it cannot be edited" });
                        }
                        Ok(_) => {
                            app.set_editor_text(text.into());
                            app.set_editor_busy(false);
                        }
                        Err(e) => {
                            app.set_overlay(0);
                            self.show_toast(&e);
                        }
                    }
                }
            }
            (Api::WriteText { path, .. }, result) => match result {
                Ok(_) => {
                    if self.editor_target == (EditorTarget::File { path: path.clone() }) {
                        app.set_editor_busy(false);
                        app.set_overlay(0);
                        self.editor_target = EditorTarget::None;
                        self.fs_refresh();
                    }
                    self.show_toast(&saved);
                }
                Err(e) => {
                    app.set_editor_busy(false);
                    self.show_toast(&e);
                }
            },
            (Api::ConfigRead, Ok(v)) => {
                app.set_config_text(v.get("yaml").and_then(Value::as_str).unwrap_or("").into());
                app.set_config_path(v.get("path").and_then(Value::as_str).unwrap_or("config.yaml").into());
                app.set_config_state(1);
            }
            (Api::ConfigRead, Err(e)) => {
                app.set_config_message(e.into());
                app.set_config_state(2);
            }
            (Api::ConfigWrite { .. }, Ok(_)) => self.show_toast(&saved),
            (Api::DefaultCwd, Ok(v)) => {
                let cwd = ["cwd", "path", "default_cwd"].iter().find_map(|k| v.get(*k).and_then(Value::as_str)).unwrap_or("").to_string();
                if cwd.is_empty() {
                    app.set_fs_message(window.global::<crate::Tr>().get_no_workspace());
                    app.set_fs_state(2);
                } else {
                    self.fs_root = cwd.clone();
                    self.fs_path = cwd.clone();
                    self.api(Api::ListDir { path: cwd });
                }
            }
            (Api::DefaultCwd, Err(e)) => {
                app.set_fs_message(e.into());
                app.set_fs_state(2);
            }
            (Api::ListDir { path }, result) => {
                if path != self.fs_path {
                    return;
                }
                match result.and_then(|v| parse_entries(&v)) {
                    Ok(entries) => self.show_fs(entries),
                    Err(e) => {
                        app.set_fs_path(self.fs_path.as_str().into());
                        app.set_fs_can_up(parent_of(&self.fs_path).is_some());
                        app.set_fs_message(e.into());
                        app.set_fs_state(2);
                    }
                }
            }
            (Api::Rename { .. } | Api::Mkdir { .. } | Api::Delete { .. }, result) => {
                if let Err(e) = result {
                    self.show_toast(&e);
                }
                self.api(Api::ListDir { path: self.fs_path.clone() });
            }
            (_, Err(e)) => self.show_toast(&e),
            _ => {}
        }
    }

    /// Demo scenes: the pages with canned content.
    pub fn demo_pages(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let skill = |name: &str, description: &str, category: &str, enabled: bool, provenance: &str| Skill {
            name: name.into(),
            description: description.into(),
            category: category.into(),
            enabled,
            provenance: provenance.into(),
        };
        self.skills_list = vec![
            skill("github-pr-review", "Review a pull request: fetch the diff, run the checks, comment inline.", "coding", true, "bundled"),
            skill("rust-ci", "Build and test a Rust workspace in GitHub Actions without building locally.", "coding", true, "agent"),
            skill("apify-actor", "Scaffold, test and deploy an Apify Actor from a short brief.", "automation", false, "hub"),
            skill("daily-brief", "Summarise inbox, calendar and news into a morning brief.", "productivity", true, "agent"),
            skill("web-research", "Search, read and cite sources for a research question.", "research", true, "bundled"),
            skill("image-generation-api", "Generate, edit (with up to 10 reference images), inpaint, outpaint, cut out, or upscale artistic image assets. Use for artwork such as illustrations or photographic-style images, not for visuals that can be generated programmatically.", "media-generation", true, "agent"),
            skill("video-generation-api", "Generate short video clips with synchronized audio (speech, sound effects, music) using the self-hosted API.", "media-generation", true, "agent"),
        ];
        self.skills_list.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
        self.filter_skills();
        app.set_skills_state(1);
        app.set_memory_path("/home/ubuntu/.hermes/profiles/echo/memories/MEMORY.md".into());
        app.set_memory_text("# Memory\n\n- 使用者偏好繁體中文回覆\n- 主機：Ubuntu 24.04 ARM64，4 OCPU / 24 GB\n- 部署一律走 GitHub Actions，不在本機建置\n- Apify 方案先做把關模式 PoC\n".into());
        app.set_memory_state(1);
        app.set_config_path("/home/ubuntu/.hermes/profiles/echo/config.yaml".into());
        app.set_config_text("model:\n  provider: zai\n  default: glm-5.3-flash\n  reasoning_effort: medium\n\nmemory:\n  memory_enabled: true\n  user_profile_enabled: true\n\nwebapp:\n  enabled: true\n  port: 9120\n\nterminal:\n  backend: local\n  cwd: /home/ubuntu/workspace\n".into());
        app.set_config_state(1);
        self.fs_path = "/home/ubuntu/workspace".into();
        self.fs_root = self.fs_path.clone();
        let entry = |name: &str, dir: bool| FsEntry {
            name: name.into(),
            path: join("/home/ubuntu/workspace", name).into(),
            is_dir: dir,
            detail: SharedString::new(),
            selected: false,
        };
        self.show_fs(vec![
            entry("hermes-mobile", true),
            entry("reports", true),
            entry("scripts", true),
            entry("apify-factory-feasibility-2026-12-11.md", false),
            entry("notes.txt", false),
            entry("package.json", false),
        ]);
    }
}

/// A new skill's `name:` line, filled from the name field when left empty.
fn fill_skill_name(text: &str, name: &str) -> String {
    if text.lines().any(|l| l.trim() == "name:") {
        text.replacen("name: \n", &format!("name: {name}\n"), 1).replacen("name:\n", &format!("name: {name}\n"), 1)
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skills_group_by_category_and_filter() {
        let skills = parse_skills(&json!([
            {"name": "b", "description": "two", "category": "x", "enabled": false},
            {"name": "a", "description": "one", "category": "x"},
            {"name": "c", "description": "three", "category": ""}
        ]));
        assert_eq!(skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["c", "a", "b"]);
        let rows = skill_rows(&skills, "");
        assert_eq!(rows[0].header, "GENERAL");
        assert_eq!(rows[1].header, "X");
        assert_eq!(rows[2].header, "");
        assert!(!rows[2].enabled);
        let found = skill_rows(&skills, "TWO");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].header, "X");
    }

    #[test]
    fn folders_and_paths() {
        let entries = parse_entries(&json!({"entries": [{"name": "src", "path": "/w/src", "isDirectory": true}]})).unwrap();
        assert!(entries[0].is_dir);
        assert!(parse_entries(&json!({"entries": [], "error": "permission-denied"})).is_err());
        assert_eq!(parent_of("/w/src"), Some("/w".into()));
        assert_eq!(parent_of("/w"), Some("/".into()));
        assert_eq!(parent_of("/"), None);
        assert_eq!(join("/w", "a.md"), "/w/a.md");
        assert_eq!(memory_path("/h/.hermes/", 1), "/h/.hermes/memories/USER.md");
        assert_eq!(memory_path("/h/.hermes", 2), "/h/.hermes/SOUL.md");
        assert_eq!(fill_skill_name(SKILL_TEMPLATE, "demo"), "---\nname: demo\ndescription: \n---\n\n# \n\n");
    }
}
