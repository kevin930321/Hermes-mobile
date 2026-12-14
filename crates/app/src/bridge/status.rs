//! What sits around the conversation: the agent's task list, the prompts queued behind the
//! running turn, what the conversation has used, the chat list's date groups, and a question
//! the agent asks while the app is not on screen.

use super::Ui;
use crate::{platform, App, QueueEntry, TodoEntry};
use hermes_core::protocol::token_count;
use hermes_core::{Command, Prompt, Queued, Todo, Usage};
use slint::{ComponentHandle, SharedString};

/// Which date group a conversation last active at `at` falls in: 0 today, 1 yesterday, 2 earlier.
pub fn day_group(at: f64, now: f64) -> u8 {
    use chrono::{Local, TimeZone};
    let day = |t: f64| Local.timestamp_opt(t as i64, 0).single().map(|d| d.date_naive());
    match (day(at), day(now)) {
        (Some(a), Some(n)) if a >= n => 0,
        (Some(a), Some(n)) if n.pred_opt() == Some(a) => 1,
        _ => 2,
    }
}

pub fn group_label(group: u8, zh: bool) -> &'static str {
    match (group, zh) {
        (0, false) => "Today",
        (0, true) => "今天",
        (1, false) => "Yesterday",
        (1, true) => "昨天",
        (_, false) => "Earlier",
        (_, true) => "更早",
    }
}

fn todo_status(status: &str) -> i32 {
    match status {
        "in_progress" => 1,
        "completed" => 2,
        "cancelled" => 3,
        _ => 0,
    }
}

/// What the folded task line names: the task in progress, else the next one waiting.
pub fn current_task(todos: &[Todo]) -> String {
    todos.iter().find(|t| t.status == "in_progress").or_else(|| todos.iter().find(|t| t.status == "pending")).map(|t| t.content.clone()).unwrap_or_default()
}

impl Ui {
    pub fn show_todos(&mut self, todos: Vec<Todo>) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let entries: Vec<TodoEntry> =
            todos.iter().map(|t| TodoEntry { text: t.content.as_str().into(), status: todo_status(&t.status), depth: t.depth.min(3) as i32 }).collect();
        app.set_todo_done(todos.iter().filter(|t| t.status == "completed").count() as i32);
        app.set_todo_current(current_task(&todos).into());
        self.todos.set_vec(entries);
    }

    pub fn show_queue(&mut self, queue: Vec<Queued>) {
        let entries: Vec<QueueEntry> =
            queue.iter().map(|q| QueueEntry { id: q.admission_id.as_str().into(), text: q.text.replace('\n', " ").trim().into() }).collect();
        self.queue.set_vec(entries);
    }

    pub fn show_usage(&mut self, usage: Option<Usage>) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.global::<App>();
        let Some(usage) = usage else {
            app.set_has_usage(false);
            return;
        };
        app.set_has_usage(true);
        app.set_usage_fill((usage.context_percent / 100.0) as f32);
        let label = if usage.context_max > 0 { format!("{}%", usage.context_percent.round() as i64) } else { token_count(usage.total) };
        app.set_usage_label(label.into());
        app.set_usage_context(
            if usage.context_max > 0 {
                format!("{} / {} ({}%)", token_count(usage.context_used), token_count(usage.context_max), usage.context_percent.round() as i64)
            } else {
                String::new()
            }
            .into(),
        );
        let tokens = if usage.total > 0 {
            if usage.input > 0 || usage.output > 0 {
                format!("{} ({} in · {} out)", token_count(usage.total), token_count(usage.input), token_count(usage.output))
            } else {
                token_count(usage.total)
            }
        } else {
            String::new()
        };
        app.set_usage_tokens(tokens.into());
        app.set_usage_cost(usage.cost_usd.filter(|c| *c > 0.0).map(|c| format!("${c:.2}")).unwrap_or_default().into());
    }

    pub fn steer_queued(&mut self, id: &str) {
        if let Some(engine) = &self.engine {
            engine.send(Command::SteerQueued(id.to_string()));
        }
    }

    pub fn cancel_queued(&mut self, id: &str, edit: bool) {
        if let Some(engine) = &self.engine {
            engine.send(Command::CancelQueued { admission_id: id.to_string(), edit });
        }
    }

    pub fn archive(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        if let Some(engine) = &self.engine {
            engine.send(Command::Archive { id: id.to_string() });
        }
    }

    pub fn compress(&mut self) {
        if let Some(engine) = &self.engine {
            engine.send(Command::Send("/compress".into()));
        }
    }

    pub fn copy_text(&mut self, text: &str) {
        let Some(window) = self.window.upgrade() else { return };
        window.invoke_copy_text(text.trim_end().into());
        let message: SharedString = window.global::<crate::Tr>().get_copied();
        self.show_toast(&message);
    }

    /// The agent waits on the person (an approval, a question): say so if they are away.
    pub fn prompt_arrived(&mut self, prompt: &Prompt) {
        if !platform::in_background() {
            return;
        }
        let zh = self.zh();
        let title = match (prompt.clarify, zh) {
            (true, false) => "Hermes has a question",
            (true, true) => "Hermes 有問題要問你",
            (false, false) => "Hermes needs your approval",
            (false, true) => "Hermes 需要你的核准",
        };
        let body = if prompt.body.trim().is_empty() { prompt.title.clone() } else { prompt.body.clone() };
        let body: String = body.chars().take(200).collect();
        if let Err(error) = platform::notify(title, &body) {
            eprintln!("hermes-mobile: notification: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_group_into_today_yesterday_earlier() {
        let now = 1_800_000_000.0;
        assert_eq!(day_group(now - 60.0, now), 0);
        assert_eq!(day_group(now - 86_400.0, now), 1);
        assert_eq!(day_group(now - 86_400.0 * 9.0, now), 2);
        assert_eq!(group_label(1, true), "昨天");
    }

    #[test]
    fn the_folded_line_names_the_task_in_progress() {
        let todo = |content: &str, status: &str| Todo { id: content.into(), content: content.into(), status: status.into(), depth: 0 };
        assert_eq!(current_task(&[todo("a", "completed"), todo("b", "in_progress"), todo("c", "pending")]), "b");
        assert_eq!(current_task(&[todo("a", "completed"), todo("c", "pending")]), "c");
        assert_eq!(current_task(&[]), "");
    }
}
