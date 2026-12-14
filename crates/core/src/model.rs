//! The transcript a conversation renders from, and the reducer that folds gateway events and
//! stored history rows into it. Pure data: no I/O, no UI types.

use crate::util::clip;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    User,
    Assistant,
    Thinking,
    Tool,
    Notice,
    Error,
    /// A delegated child agent: `title` its goal, `detail` what it is doing, `text` its summary,
    /// `tool_id` its subagent id, `status` how it ended.
    Subagent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

/// One transcript entry. Which fields carry meaning depends on `kind`:
/// messages use `text`; tool rows use `title` (what ran), `detail` (its arguments in short),
/// `text` (its output) and `status`.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: u64,
    pub kind: ItemKind,
    pub text: String,
    pub title: String,
    pub detail: String,
    pub status: ToolStatus,
    /// Still being written to by the live turn.
    pub streaming: bool,
    pub tool_id: String,
    pub duration: Option<f64>,
    /// When the item began (Unix seconds): the stored row's time, or when the event arrived.
    pub timestamp: f64,
    /// The stored row a person's message is (rewinds address it); none until it is reloaded.
    pub row_id: Option<i64>,
}

impl Item {
    fn new(id: u64, kind: ItemKind, text: impl Into<String>) -> Self {
        Item {
            id,
            kind,
            text: text.into(),
            title: String::new(),
            detail: String::new(),
            status: ToolStatus::Done,
            streaming: false,
            tool_id: String::new(),
            duration: None,
            timestamp: crate::util::now_secs(),
            row_id: None,
        }
    }
}

/// What a reducer step did to the item list, by index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Reset,
    Appended(usize),
    Updated(usize),
}

/// Output kept per tool row; the full result stays on the gateway.
const TOOL_OUTPUT_MAX: usize = 6000;
/// How many stored rows a freshly opened conversation shows.
pub const HISTORY_WINDOW: usize = 400;

#[derive(Debug, Default)]
pub struct Transcript {
    pub items: Vec<Item>,
    next_id: u64,
    open_assistant: Option<usize>,
    open_thinking: Option<usize>,
    /// A prompt this client just submitted: its `message.start` must not echo the user row again.
    pub awaiting_start: bool,
    /// The live turn has produced assistant text (so `message.complete` need not add it).
    turn_has_text: bool,
    /// Stored rows that were not loaded because the conversation is longer than the window.
    pub omitted: usize,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A stored row's display text: the projected `text`, else the raw `content` (a string, or a
/// multipart list whose text parts are joined and whose other parts are named).
fn row_text(row: &Value) -> String {
    if let Some(t) = row.get("text").and_then(Value::as_str) {
        return t.to_string();
    }
    match row.get("content") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(t) => Some(t.clone()),
                Value::Object(_) => {
                    if let Some(t) = part.get("text").and_then(Value::as_str) {
                        Some(t.to_string())
                    } else {
                        part.get("type").and_then(Value::as_str).map(|ty| if ty.contains("image") { "[image]".to_string() } else { format!("[{ty}]") })
                    }
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A short, human label for a tool call: the gateway's own label when it sent one, else the
/// tool's name with underscores opened up.
fn tool_title(payload: &Value) -> String {
    if let Some(label) = payload.get("labels").and_then(Value::as_array).and_then(|l| l.first()) {
        let text = s(label, "text");
        if !text.is_empty() {
            let emoji = s(label, "emoji");
            return if emoji.is_empty() { text.to_string() } else { format!("{emoji} {text}") };
        }
    }
    let name = s(payload, "name");
    if name.is_empty() {
        "tool".into()
    } else {
        name.replace('_', " ")
    }
}

fn tool_detail(payload: &Value) -> String {
    for key in ["context", "preview", "args_text"] {
        let v = s(payload, key);
        if !v.trim().is_empty() {
            return clip(v.trim(), 400);
        }
    }
    match payload.get("args") {
        Some(Value::Object(map)) if !map.is_empty() => {
            // The first scalar argument is nearly always the one worth showing (path, command, query).
            for (k, v) in map {
                match v {
                    Value::String(t) if !t.is_empty() => return clip(&format!("{k}: {t}"), 400),
                    Value::Number(n) => return format!("{k}: {n}"),
                    _ => {}
                }
            }
            clip(&Value::Object(map.clone()).to_string(), 400)
        }
        _ => String::new(),
    }
}

fn tool_output(payload: &Value) -> String {
    for key in ["result_text", "summary", "inline_diff"] {
        let v = s(payload, key);
        if !v.trim().is_empty() {
            return clip(v.trim_end(), TOOL_OUTPUT_MAX);
        }
    }
    match payload.get("result") {
        Some(Value::String(t)) => clip(t.trim_end(), TOOL_OUTPUT_MAX),
        Some(Value::Null) | None => String::new(),
        Some(other) => clip(&serde_json::to_string_pretty(other).unwrap_or_default(), TOOL_OUTPUT_MAX),
    }
}

fn looks_failed(payload: &Value) -> bool {
    match payload.get("result") {
        Some(Value::Object(map)) => {
            map.get("success") == Some(&Value::Bool(false))
                || map.get("ok") == Some(&Value::Bool(false))
                || matches!(map.get("error"), Some(Value::String(e)) if !e.is_empty())
        }
        _ => false,
    }
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        *self = Transcript { next_id: self.next_id, ..Default::default() };
    }

    fn push(&mut self, kind: ItemKind, text: impl Into<String>) -> usize {
        self.next_id += 1;
        self.items.push(Item::new(self.next_id, kind, text));
        self.items.len() - 1
    }

    fn close_assistant(&mut self) -> Option<Change> {
        let idx = self.open_assistant.take()?;
        let item = self.items.get_mut(idx)?;
        item.streaming = false;
        Some(Change::Updated(idx))
    }

    fn close_thinking(&mut self) -> Option<Change> {
        let idx = self.open_thinking.take()?;
        let item = self.items.get_mut(idx)?;
        item.streaming = false;
        Some(Change::Updated(idx))
    }

    /// Add the person's own prompt ahead of the gateway's acknowledgement.
    pub fn push_user(&mut self, text: &str) -> Change {
        self.awaiting_start = true;
        self.turn_has_text = false;
        Change::Appended(self.push(ItemKind::User, text))
    }

    pub fn push_notice(&mut self, text: &str) -> Change {
        Change::Appended(self.push(ItemKind::Notice, text))
    }

    pub fn push_error(&mut self, text: &str) -> Change {
        Change::Appended(self.push(ItemKind::Error, text))
    }

    /// A command's output, shown as a reply.
    pub fn push_output(&mut self, text: &str) -> Change {
        Change::Appended(self.push(ItemKind::Assistant, text))
    }

    /// Drop the item at `index` and everything after it (a rewind).
    pub fn truncate_at(&mut self, index: usize) {
        self.items.truncate(index);
        self.open_assistant = self.open_assistant.filter(|i| *i < index);
        self.open_thinking = self.open_thinking.filter(|i| *i < index);
        self.awaiting_start = false;
        self.turn_has_text = false;
    }

    /// Where a person's message stands among the person's messages: its ordinal (counting only
    /// what is loaded) and how many come after it.
    pub fn user_position(&self, index: usize) -> (usize, usize) {
        let before = self.items[..index].iter().filter(|i| i.kind == ItemKind::User).count();
        let after = self.items[index + 1..].iter().filter(|i| i.kind == ItemKind::User).count();
        (before, after)
    }

    /// Give the surviving messages the row ids a rewrite assigned them (newest last).
    pub fn rebind_row_ids(&mut self, ids: &[Option<i64>], skip_last: usize) {
        let users: Vec<usize> = self.items.iter().enumerate().filter(|(_, i)| i.kind == ItemKind::User).map(|(k, _)| k).collect();
        let users = &users[..users.len().saturating_sub(skip_last)];
        for (slot, id) in users.iter().rev().zip(ids.iter().rev()) {
            self.items[*slot].row_id = *id;
        }
    }

    /// Replace the transcript with stored display rows (`display_messages` of a snapshot, or
    /// `session.history`). Only the last [`HISTORY_WINDOW`] rows are kept.
    pub fn load_history(&mut self, rows: &[Value]) {
        self.clear();
        self.omitted = rows.len().saturating_sub(HISTORY_WINDOW);
        for row in &rows[self.omitted..] {
            let first_new = self.items.len();
            self.load_row(row);
            if let Some(ts) = row.get("timestamp").and_then(Value::as_f64).filter(|t| *t > 0.0) {
                for item in &mut self.items[first_new..] {
                    item.timestamp = ts;
                }
            }
        }
    }

    fn load_row(&mut self, row: &Value) {
        {
            let role = s(row, "role");
            let display_kind = s(row, "display_kind");
            if display_kind == "hidden" {
                return;
            }
            if s(row, "row_kind") == "compaction" || display_kind == "compaction" {
                self.push(ItemKind::Notice, "Earlier messages were compacted");
                return;
            }
            let text = row_text(row);
            match role {
                "user" => {
                    if !display_kind.is_empty() {
                        // A gateway-started turn (process completion, async result): a timeline
                        // marker with the gateway's own wording, never a user bubble.
                        let shown = row.get("display_metadata").map(|m| s(m, "display_text")).filter(|t| !t.is_empty()).unwrap_or(&text).to_string();
                        if !shown.trim().is_empty() {
                            self.push(ItemKind::Notice, clip(shown.trim(), 300));
                        }
                    } else if !text.trim().is_empty() {
                        let idx = self.push(ItemKind::User, text);
                        self.items[idx].row_id = row.get("row_id").and_then(Value::as_i64);
                    }
                }
                "assistant" => {
                    let reasoning = s(row, "reasoning");
                    if !reasoning.trim().is_empty() {
                        self.push(ItemKind::Thinking, reasoning.trim());
                    }
                    if !text.trim().is_empty() {
                        self.push(ItemKind::Assistant, text);
                    }
                }
                "tool" => {
                    let idx = self.push(ItemKind::Tool, clip(text.trim_end(), TOOL_OUTPUT_MAX));
                    let item = &mut self.items[idx];
                    item.title = tool_title(row);
                    item.detail = tool_detail(row);
                    item.tool_id = s(row, "tool_call_id").to_string();
                }
                _ => {}
            }
        }
    }

    /// Fold one gateway event into the transcript. Unknown event types change nothing.
    pub fn apply_event(&mut self, ty: &str, payload: &Value) -> Vec<Change> {
        let mut changes = Vec::new();
        match ty {
            "message.start" => {
                changes.extend(self.close_assistant());
                changes.extend(self.close_thinking());
                self.turn_has_text = false;
                if self.awaiting_start {
                    self.awaiting_start = false;
                } else {
                    // A turn this client did not submit: another client's prompt, or one the
                    // gateway started itself.
                    let kind = s(payload, "display_kind");
                    if kind == "hidden" {
                        // nothing to show
                    } else if !kind.is_empty() {
                        let shown = s(payload, "display_text");
                        if !shown.trim().is_empty() {
                            changes.push(Change::Appended(self.push(ItemKind::Notice, clip(shown.trim(), 300))));
                        }
                    } else {
                        let text = s(payload, "text");
                        if !text.trim().is_empty() {
                            changes.push(Change::Appended(self.push(ItemKind::User, text)));
                        }
                    }
                }
            }
            "message.delta" => match payload.get("text").and_then(Value::as_str) {
                Some(text) if !text.is_empty() => {
                    changes.extend(self.close_thinking());
                    self.turn_has_text = true;
                    match self.open_assistant {
                        Some(idx) => {
                            self.items[idx].text.push_str(text);
                            changes.push(Change::Updated(idx));
                        }
                        None => {
                            let idx = self.push(ItemKind::Assistant, text);
                            self.items[idx].streaming = true;
                            self.open_assistant = Some(idx);
                            changes.push(Change::Appended(idx));
                        }
                    }
                }
                Some(_) => {}
                // A null text is a segment boundary.
                None => changes.extend(self.close_assistant()),
            },
            "message.interim" => {
                let already = payload.get("already_streamed").and_then(Value::as_bool).unwrap_or(false);
                let text = s(payload, "text");
                if !already && !text.trim().is_empty() {
                    changes.extend(self.close_thinking());
                    match self.open_assistant {
                        Some(idx) if self.items[idx].text.trim().is_empty() => {
                            self.items[idx].text = text.to_string();
                            changes.push(Change::Updated(idx));
                        }
                        _ => {
                            changes.extend(self.close_assistant());
                            changes.push(Change::Appended(self.push(ItemKind::Assistant, text)));
                        }
                    }
                    self.turn_has_text = true;
                }
                changes.extend(self.close_assistant());
            }
            "reasoning.delta" | "thinking.delta" => {
                let text = s(payload, "text");
                if !text.is_empty() {
                    changes.extend(self.close_assistant());
                    match self.open_thinking {
                        Some(idx) => {
                            self.items[idx].text.push_str(text);
                            changes.push(Change::Updated(idx));
                        }
                        None => {
                            let idx = self.push(ItemKind::Thinking, text);
                            self.items[idx].streaming = true;
                            self.open_thinking = Some(idx);
                            changes.push(Change::Appended(idx));
                        }
                    }
                }
            }
            "reasoning.available" => {
                let text = s(payload, "text");
                // Streaming providers already delivered it as deltas.
                if !text.trim().is_empty() && self.open_thinking.is_none() && !self.last_is(ItemKind::Thinking) {
                    changes.extend(self.close_assistant());
                    changes.push(Change::Appended(self.push(ItemKind::Thinking, text.trim())));
                }
                changes.extend(self.close_thinking());
            }
            ty if ty.starts_with("subagent.") => changes.extend(self.apply_subagent(ty, payload)),
            "tool.start" => {
                changes.extend(self.close_assistant());
                changes.extend(self.close_thinking());
                let idx = self.push(ItemKind::Tool, "");
                let item = &mut self.items[idx];
                item.title = tool_title(payload);
                item.detail = tool_detail(payload);
                item.tool_id = s(payload, "tool_id").to_string();
                item.status = ToolStatus::Running;
                item.streaming = true;
                changes.push(Change::Appended(idx));
            }
            "tool.progress" => {
                if let Some(idx) = self.tool_index(s(payload, "tool_id")) {
                    let message = s(payload, "message");
                    let percent = payload.get("percent").and_then(Value::as_i64);
                    let line = match (message.is_empty(), percent) {
                        (false, Some(p)) => format!("{message} ({p}%)"),
                        (false, None) => message.to_string(),
                        (true, Some(p)) => format!("{p}%"),
                        (true, None) => String::new(),
                    };
                    if !line.is_empty() && self.items[idx].text != line {
                        self.items[idx].text = line;
                        changes.push(Change::Updated(idx));
                    }
                }
            }
            "tool.complete" => {
                let idx = match self.tool_index(s(payload, "tool_id")) {
                    Some(idx) => idx,
                    None => {
                        // The start frame was missed (joined mid-turn): show the finished call.
                        changes.extend(self.close_assistant());
                        let idx = self.push(ItemKind::Tool, "");
                        self.items[idx].title = tool_title(payload);
                        self.items[idx].detail = tool_detail(payload);
                        self.items[idx].tool_id = s(payload, "tool_id").to_string();
                        changes.push(Change::Appended(idx));
                        idx
                    }
                };
                let item = &mut self.items[idx];
                item.text = tool_output(payload);
                item.status = if looks_failed(payload) { ToolStatus::Failed } else { ToolStatus::Done };
                item.streaming = false;
                item.duration = payload.get("duration_s").and_then(Value::as_f64);
                if item.detail.is_empty() {
                    item.detail = tool_detail(payload);
                }
                changes.push(Change::Updated(idx));
            }
            "message.complete" => {
                changes.extend(self.close_thinking());
                let status = s(payload, "status");
                let final_text = payload.get("text").and_then(Value::as_str).unwrap_or("");
                if !self.turn_has_text && !final_text.trim().is_empty() && status != "error" {
                    // A provider that does not stream: the reply arrives whole.
                    changes.extend(self.close_assistant());
                    changes.push(Change::Appended(self.push(ItemKind::Assistant, final_text)));
                }
                changes.extend(self.close_assistant());
                changes.extend(self.settle_running_tools(status == "interrupted"));
                if status == "error" {
                    let mut message = s(payload, "error").to_string();
                    if message.is_empty() {
                        message = s(payload, "failure_reason").to_string();
                    }
                    if message.is_empty() {
                        message = if final_text.trim().is_empty() { "The turn failed".to_string() } else { final_text.to_string() };
                    }
                    changes.push(Change::Appended(self.push(ItemKind::Error, message)));
                } else if status == "interrupted" {
                    changes.push(Change::Appended(self.push(ItemKind::Notice, "Stopped")));
                }
                let warning = s(payload, "warning");
                if !warning.trim().is_empty() {
                    changes.push(Change::Appended(self.push(ItemKind::Notice, warning.trim())));
                }
                self.turn_has_text = false;
                self.awaiting_start = false;
            }
            "error" => {
                let message = s(payload, "message");
                if !message.trim().is_empty() {
                    changes.extend(self.close_assistant());
                    changes.push(Change::Appended(self.push(ItemKind::Error, message.trim())));
                }
            }
            "notice" => {
                let message = s(payload, "message");
                if !message.trim().is_empty() {
                    changes.push(Change::Appended(self.push(ItemKind::Notice, message.trim())));
                }
            }
            _ => {}
        }
        changes
    }

    /// Close everything a turn left open, when the client learns the turn is over without
    /// having seen its `message.complete` (a reconnect, a session that reports idle).
    pub fn settle(&mut self) -> Vec<Change> {
        let mut changes = Vec::new();
        changes.extend(self.close_assistant());
        changes.extend(self.close_thinking());
        changes.extend(self.settle_running_tools(true));
        self.awaiting_start = false;
        changes
    }

    fn settle_running_tools(&mut self, interrupted: bool) -> Vec<Change> {
        let mut changes = Vec::new();
        for (idx, item) in self.items.iter_mut().enumerate() {
            if matches!(item.kind, ItemKind::Tool | ItemKind::Subagent) && item.status == ToolStatus::Running {
                item.status = if interrupted { ToolStatus::Failed } else { ToolStatus::Done };
                item.streaming = false;
                changes.push(Change::Updated(idx));
            }
        }
        changes
    }

    /// A `subagent.*` frame: one row per child, updated as it works.
    fn apply_subagent(&mut self, ty: &str, payload: &Value) -> Vec<Change> {
        let mut changes = Vec::new();
        let goal = s(payload, "goal").trim().to_string();
        let mut key = s(payload, "subagent_id").to_string();
        if key.is_empty() {
            let index = payload.get("task_index").and_then(Value::as_i64).unwrap_or(0);
            key = format!("{index}:{goal}");
        }
        let found = self.items.iter().rposition(|i| i.kind == ItemKind::Subagent && i.tool_id == key);
        let idx = match found {
            Some(idx) => idx,
            None => {
                if goal.is_empty() && ty != "subagent.start" && ty != "subagent.spawn_requested" {
                    return changes;
                }
                changes.extend(self.close_assistant());
                changes.extend(self.close_thinking());
                let idx = self.push(ItemKind::Subagent, "");
                let item = &mut self.items[idx];
                item.tool_id = key;
                item.status = ToolStatus::Running;
                item.streaming = true;
                changes.push(Change::Appended(idx));
                idx
            }
        };
        let item = &mut self.items[idx];
        if !goal.is_empty() {
            item.title = clip(&goal.replace('\n', " "), 120);
        }
        match ty {
            "subagent.tool" => {
                let tool = s(payload, "tool_name").replace('_', " ");
                let preview = s(payload, "tool_preview").trim().replace('\n', " ");
                item.detail = match (tool.is_empty(), preview.is_empty()) {
                    (false, false) => clip(&format!("{tool} {preview}"), 120),
                    (false, true) => tool,
                    (true, _) => clip(&preview, 120),
                };
            }
            "subagent.thinking" => item.detail = "thinking".into(),
            "subagent.progress" => {
                let text = s(payload, "text").trim().replace('\n', " ");
                if !text.is_empty() {
                    item.detail = clip(&text, 120);
                }
            }
            "subagent.complete" => {
                let status = s(payload, "status");
                item.status = if matches!(status, "failed" | "error" | "timeout" | "interrupted") { ToolStatus::Failed } else { ToolStatus::Done };
                item.streaming = false;
                item.detail = if item.status == ToolStatus::Failed { status.to_string() } else { String::new() };
                let summary = s(payload, "summary").trim();
                if !summary.is_empty() {
                    item.text = summary.to_string();
                }
                item.duration = payload.get("duration_seconds").and_then(Value::as_f64);
            }
            _ => {}
        }
        if !changes.iter().any(|c| *c == Change::Appended(idx)) {
            changes.push(Change::Updated(idx));
        }
        changes
    }

    fn tool_index(&self, tool_id: &str) -> Option<usize> {
        if tool_id.is_empty() {
            return None;
        }
        self.items.iter().rposition(|item| item.kind == ItemKind::Tool && item.tool_id == tool_id)
    }

    fn last_is(&self, kind: ItemKind) -> bool {
        self.items.last().map(|item| item.kind == kind).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kinds(t: &Transcript) -> Vec<ItemKind> {
        t.items.iter().map(|i| i.kind).collect()
    }

    #[test]
    fn streams_one_reply() {
        let mut t = Transcript::new();
        assert_eq!(t.push_user("hi"), Change::Appended(0));
        assert!(t.apply_event("message.start", &json!({})).is_empty());
        assert_eq!(t.apply_event("message.delta", &json!({"text": "Hel"})), vec![Change::Appended(1)]);
        assert_eq!(t.apply_event("message.delta", &json!({"text": "lo"})), vec![Change::Updated(1)]);
        assert!(t.items[1].streaming);
        let done = t.apply_event("message.complete", &json!({"text": "Hello", "status": "complete"}));
        assert_eq!(done, vec![Change::Updated(1)]);
        assert_eq!(t.items[1].text, "Hello");
        assert!(!t.items[1].streaming);
        assert_eq!(kinds(&t), vec![ItemKind::User, ItemKind::Assistant]);
    }

    #[test]
    fn subagents_get_one_row_each() {
        let mut t = Transcript::new();
        t.push_user("research");
        t.apply_event("message.start", &json!({}));
        t.apply_event("subagent.start", &json!({"goal": "Find docs", "task_count": 2, "task_index": 0, "subagent_id": "s1"}));
        t.apply_event("subagent.start", &json!({"goal": "Find code", "task_count": 2, "task_index": 1, "subagent_id": "s2"}));
        t.apply_event(
            "subagent.tool",
            &json!({"goal": "Find docs", "task_count": 2, "task_index": 0, "subagent_id": "s1", "tool_name": "web_search", "tool_preview": "hermes"}),
        );
        t.apply_event("subagent.complete", &json!({"goal": "Find docs", "task_count": 2, "task_index": 0, "subagent_id": "s1", "status": "completed", "summary": "Found it", "duration_seconds": 4.0}));
        let subs: Vec<&Item> = t.items.iter().filter(|i| i.kind == ItemKind::Subagent).collect();
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].title, "Find docs");
        assert_eq!(subs[0].status, ToolStatus::Done);
        assert_eq!(subs[0].text, "Found it");
        assert_eq!(subs[1].status, ToolStatus::Running);
        t.settle();
        assert_eq!(t.items.iter().filter(|i| i.kind == ItemKind::Subagent).last().unwrap().status, ToolStatus::Failed);
    }

    #[test]
    fn tool_call_splits_the_reply_into_segments() {
        let mut t = Transcript::new();
        t.push_user("list files");
        t.apply_event("message.start", &json!({}));
        t.apply_event("reasoning.delta", &json!({"text": "need ls"}));
        t.apply_event("message.delta", &json!({"text": "Let me look."}));
        t.apply_event("tool.start", &json!({"tool_id": "t1", "name": "run_command", "args": {"command": "ls -la"}}));
        assert_eq!(t.items[3].title, "run command");
        assert_eq!(t.items[3].detail, "command: ls -la");
        assert_eq!(t.items[3].status, ToolStatus::Running);
        t.apply_event("tool.progress", &json!({"tool_id": "t1", "name": "run_command", "progress": 1, "percent": 50}));
        assert_eq!(t.items[3].text, "50%");
        t.apply_event("tool.complete", &json!({"tool_id": "t1", "name": "run_command", "result_text": "a.txt\n", "duration_s": 0.4}));
        assert_eq!(t.items[3].status, ToolStatus::Done);
        assert_eq!(t.items[3].text, "a.txt");
        assert_eq!(t.items[3].duration, Some(0.4));
        t.apply_event("message.delta", &json!({"text": "One file."}));
        t.apply_event("message.complete", &json!({"text": "Let me look.One file.", "status": "complete"}));
        assert_eq!(kinds(&t), vec![ItemKind::User, ItemKind::Thinking, ItemKind::Assistant, ItemKind::Tool, ItemKind::Assistant]);
        assert_eq!(t.items[2].text, "Let me look.");
        assert_eq!(t.items[4].text, "One file.");
        assert!(t.items.iter().all(|i| !i.streaming));
    }

    #[test]
    fn non_streaming_reply_arrives_on_complete() {
        let mut t = Transcript::new();
        t.push_user("q");
        t.apply_event("message.start", &json!({}));
        t.apply_event("message.complete", &json!({"text": "whole answer", "status": "complete"}));
        assert_eq!(kinds(&t), vec![ItemKind::User, ItemKind::Assistant]);
        assert_eq!(t.items[1].text, "whole answer");
    }

    #[test]
    fn failed_and_interrupted_turns() {
        let mut t = Transcript::new();
        t.push_user("q");
        t.apply_event("message.start", &json!({}));
        t.apply_event("tool.start", &json!({"tool_id": "t9", "name": "web_search", "context": "rust slint"}));
        t.apply_event("message.complete", &json!({"status": "interrupted"}));
        assert_eq!(t.items[1].status, ToolStatus::Failed);
        assert_eq!(kinds(&t), vec![ItemKind::User, ItemKind::Tool, ItemKind::Notice]);

        t.push_user("again");
        t.apply_event("message.start", &json!({}));
        t.apply_event("message.complete", &json!({"status": "error", "error": "rate limited"}));
        assert_eq!(t.items.last().unwrap().kind, ItemKind::Error);
        assert_eq!(t.items.last().unwrap().text, "rate limited");
    }

    #[test]
    fn a_turn_from_another_client_shows_its_prompt() {
        let mut t = Transcript::new();
        t.apply_event("message.start", &json!({"text": "from desktop"}));
        t.apply_event("message.delta", &json!({"text": "ok"}));
        assert_eq!(kinds(&t), vec![ItemKind::User, ItemKind::Assistant]);
        assert_eq!(t.items[0].text, "from desktop");
        // A gateway-started turn is a marker, and a hidden one shows nothing.
        t.apply_event("message.start", &json!({"display_kind": "process_complete", "display_text": "Build finished"}));
        t.apply_event("message.start", &json!({"display_kind": "hidden", "text": "scaffold"}));
        assert_eq!(kinds(&t), vec![ItemKind::User, ItemKind::Assistant, ItemKind::Notice]);
    }

    #[test]
    fn history_rows_become_items() {
        let mut t = Transcript::new();
        t.load_history(&[
            json!({"role": "user", "text": "Outline the milestones"}),
            json!({"role": "assistant", "text": "Here are three", "reasoning": "plan"}),
            json!({"role": "tool", "name": "read_file", "context": "README.md", "text": "# Title", "tool_call_id": "c1"}),
            json!({"role": "user", "text": "secret", "display_kind": "hidden"}),
            json!({"role": "user", "content": [{"type": "text", "text": "look"}, {"type": "image_url"}]}),
            json!({"role": "system", "text": "ignored"}),
            json!({"role": "assistant", "row_kind": "compaction"}),
        ]);
        assert_eq!(kinds(&t), vec![ItemKind::User, ItemKind::Thinking, ItemKind::Assistant, ItemKind::Tool, ItemKind::User, ItemKind::Notice]);
        assert_eq!(t.items[3].title, "read file");
        assert_eq!(t.items[3].detail, "README.md");
        assert_eq!(t.items[3].text, "# Title");
        assert_eq!(t.items[4].text, "look\n[image]");
        assert!(t.items.iter().all(|i| !i.streaming));
    }

    #[test]
    fn long_history_keeps_the_tail() {
        let rows: Vec<Value> = (0..HISTORY_WINDOW + 25).map(|n| json!({"role": "user", "text": format!("m{n}")})).collect();
        let mut t = Transcript::new();
        t.load_history(&rows);
        assert_eq!(t.items.len(), HISTORY_WINDOW);
        assert_eq!(t.omitted, 25);
        assert_eq!(t.items[0].text, "m25");
    }

    #[test]
    fn ids_stay_unique_across_reloads() {
        let mut t = Transcript::new();
        t.push_user("a");
        let first = t.items[0].id;
        t.load_history(&[json!({"role": "user", "text": "b"})]);
        assert!(t.items[0].id > first);
    }

    #[test]
    fn rewinding_drops_the_tail_and_keeps_row_ids() {
        let mut t = Transcript::new();
        t.load_history(&[
            json!({"role": "user", "text": "one", "row_id": 10}),
            json!({"role": "assistant", "text": "a"}),
            json!({"role": "user", "text": "two", "row_id": 12}),
            json!({"role": "assistant", "text": "b"}),
        ]);
        assert_eq!(t.items[2].row_id, Some(12));
        assert_eq!(t.user_position(0), (0, 1));
        assert_eq!(t.user_position(2), (1, 0));
        t.truncate_at(2);
        assert_eq!(t.items.len(), 2);
        t.push_user("two, edited");
        t.rebind_row_ids(&[Some(20)], 1);
        assert_eq!(t.items[0].row_id, Some(20));
        assert_eq!(t.items[2].row_id, None);
    }

    #[test]
    fn tool_failure_is_read_from_the_result() {
        let mut t = Transcript::new();
        t.apply_event("tool.complete", &json!({"tool_id": "x", "name": "patch", "result": {"success": false, "error": "no match"}}));
        assert_eq!(t.items[0].status, ToolStatus::Failed);
        assert!(t.items[0].text.contains("no match"));
    }
}
