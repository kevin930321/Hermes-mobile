//! Client core for Hermes Mobile: everything that talks to a Hermes gateway, and nothing that
//! draws. The UI crate sends [`engine::Command`]s and renders [`engine::Update`]s.

pub mod api;
pub mod auth;
pub mod demo;
pub mod engine;
pub mod markdown;
pub mod model;
pub mod protocol;
pub mod store;
pub mod util;

pub use api::Api;
pub use engine::{Command, Engine, Phase, SessionView, Update, Upload};
pub use model::{Item, ItemKind, ToolStatus};
pub use protocol::{Prompt, ProviderModels, Queued, SessionRow, Todo, Usage};
pub use store::Settings;
