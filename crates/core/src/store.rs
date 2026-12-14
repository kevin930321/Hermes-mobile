//! What the app remembers between launches: the gateway it is signed in to and its settings.
//! One JSON file in the app's private data directory.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// No credential: a gateway with its sign-in gate off.
    #[default]
    None,
    /// A provisioned deployment session token.
    Token,
    /// Access and refresh tokens from a native sign-in.
    Bearer,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Saved {
    pub url: String,
    pub mode: AuthMode,
    pub provider: String,
    pub user: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: f64,
    pub session_token: String,
}

impl Saved {
    /// The credential REST calls present, if any.
    pub fn bearer(&self) -> Option<&str> {
        match self.mode {
            AuthMode::None => None,
            AuthMode::Token => Some(self.session_token.as_str()),
            AuthMode::Bearer => Some(self.access_token.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `dark` or `light`.
    pub theme: String,
    /// Conversation text size multiplier (the desktop app's "Chat Text Size", 110% by default).
    pub chat_scale: f32,
    /// `en` or `zh-TW`; empty follows the device.
    pub language: String,
    /// The artwork shown at the last launch, so the next one shows the following one.
    pub artwork: u32,
    /// The gateway address last typed, to prefill the sign-in form.
    pub last_url: String,
    pub last_user: String,
    /// The agent (profile) last picked, so the app reopens on it.
    pub agent: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: "system".into(),
            chat_scale: 1.0,
            language: String::new(),
            artwork: 0,
            last_url: String::new(),
            last_user: String::new(),
            agent: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
struct Data {
    connection: Option<Saved>,
    settings: Settings,
}

#[derive(Debug)]
pub struct Store {
    path: Option<PathBuf>,
    data: Data,
}

impl Store {
    /// Load `hermes-mobile.json` from `dir`. A missing or unreadable file starts fresh; `None`
    /// keeps everything in memory only.
    pub fn open(dir: Option<PathBuf>) -> Self {
        let path = dir.map(|d| d.join("hermes-mobile.json"));
        let data = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|text| serde_json::from_str::<Data>(&text).ok()).unwrap_or_default();
        Store { path, data }
    }

    pub fn connection(&self) -> Option<&Saved> {
        self.data.connection.as_ref()
    }

    pub fn set_connection(&mut self, saved: Option<Saved>) {
        self.data.connection = saved;
        self.save();
    }

    pub fn settings(&self) -> &Settings {
        &self.data.settings
    }

    pub fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.data.settings);
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let Ok(text) = serde_json::to_string_pretty(&self.data) else { return };
        // Write beside the file and rename over it, so a kill mid-write never leaves half a file.
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("hermes-mobile-test-{}", crate::util::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let mut store = Store::open(Some(dir.clone()));
            assert!(store.connection().is_none());
            assert_eq!(store.settings().theme, "system");
            store.set_connection(Some(Saved { url: "http://box:9120".into(), mode: AuthMode::Bearer, access_token: "at".into(), ..Default::default() }));
            store.update_settings(|s| s.chat_scale = 1.25);
        }
        let store = Store::open(Some(dir.clone()));
        let saved = store.connection().unwrap();
        assert_eq!(saved.url, "http://box:9120");
        assert_eq!(saved.bearer(), Some("at"));
        assert_eq!(store.settings().chat_scale, 1.25);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tolerates_old_and_broken_files() {
        let dir = std::env::temp_dir().join(format!("hermes-mobile-test-{}", crate::util::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hermes-mobile.json"), r#"{"settings":{"theme":"light"}}"#).unwrap();
        let store = Store::open(Some(dir.clone()));
        assert_eq!(store.settings().theme, "light");
        assert_eq!(store.settings().chat_scale, 1.0);
        std::fs::write(dir.join("hermes-mobile.json"), "{broken").unwrap();
        assert_eq!(Store::open(Some(dir.clone())).settings().theme, "system");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_only_store_never_touches_disk() {
        let mut store = Store::open(None);
        store.set_connection(Some(Saved { url: "x".into(), mode: AuthMode::Token, session_token: "tok".into(), ..Default::default() }));
        assert_eq!(store.connection().unwrap().bearer(), Some("tok"));
    }
}
