//! A canned conversation for screenshots and UI checks: the same [`Update`]s a live gateway
//! would produce, built through the real reducer so the demo cannot drift from the product.

use crate::engine::{Phase, SessionView, Update};
use crate::model::Transcript;
use crate::protocol::{Prompt, ProviderModels, SessionRow};
use crate::util::now_secs;
use serde_json::json;

fn row(id: &str, title: &str, age_days: f64, pinned: bool, running: bool) -> SessionRow {
    SessionRow {
        id: id.into(),
        title: title.into(),
        preview: String::new(),
        last_active: now_secs() - age_days * 86_400.0,
        message_count: 12,
        running,
        pinned,
        source: "gui".into(),
        profile: "echo".into(),
    }
}

pub fn sessions() -> Vec<SessionRow> {
    vec![
        row("s-pin-1", "Q4 launch plan for Portal", 16.0, true, false),
        row("s-pin-2", "Weekly investor update draft", 17.0, true, false),
        row("s-now", "Outline the 3 key milestones for the Q4 desktop workspace launch", 0.0, false, false),
        row("s-2", "Hiring loop: staff designer", 19.0, false, false),
        row("s-3", "把部署腳本改寫成 Rust", 2.0, false, true),
        row("s-4", "Fix flaky gateway reconnect test", 3.2, false, false),
        row("s-5", "Summarise the design review notes", 5.0, false, false),
        row("s-6", "Draft the release notes for 1.0.3", 9.0, false, false),
    ]
}

pub fn agents() -> Update {
    use crate::protocol::Agent;
    Update::Agents {
        agents: vec![
            Agent { name: "default".into(), label: "Hermes".into(), is_default: true, has_avatar: false, chats: 3, home: "/home/ubuntu/.hermes".into() },
            Agent {
                name: "echo".into(),
                label: "Echo".into(),
                is_default: false,
                has_avatar: false,
                chats: 8,
                home: "/home/ubuntu/.hermes/profiles/echo".into(),
            },
        ],
        selected: "echo".into(),
    }
}

pub fn models() -> Update {
    Update::Models {
        providers: vec![
            ProviderModels {
                slug: "anthropic".into(),
                name: "Anthropic".into(),
                current: true,
                models: vec!["claude-sonnet-4.5".into(), "claude-opus-4.5".into(), "claude-haiku-4.5".into()],
                efforts: [("claude-sonnet-4.5".to_string(), vec!["low".to_string(), "medium".to_string(), "high".to_string(), "max".to_string()])]
                    .into_iter()
                    .collect(),
                caps: [(
                    "claude-sonnet-4.5".to_string(),
                    crate::protocol::ModelCaps {
                        reasoning: true,
                        can_disable: true,
                        fast: true,
                        efforts: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
                    },
                )]
                .into_iter()
                .collect(),
            },
            ProviderModels {
                slug: "openrouter".into(),
                name: "OpenRouter".into(),
                current: false,
                models: vec!["deepseek/deepseek-v4-flash".into(), "google/gemini-3-pro".into()],
                efforts: Default::default(),
                caps: Default::default(),
            },
        ],
        model: "claude-sonnet-4.5".into(),
        provider: "anthropic".into(),
    }
}

/// Suggestions for `/mo`.
pub fn completions() -> Vec<crate::protocol::Completion> {
    [("/model", "Switch the model for this chat"), ("/moa", "Mixture of agents"), ("/mode", "Show or change the mode")]
        .into_iter()
        .map(|(text, meta)| crate::protocol::Completion { text: text.into(), display: text.into(), meta: meta.into() })
        .collect()
}

const REPLY: &str = "Here are the three milestones for the Q4 desktop workspace launch:\n\n1. **Unified navigation & splits** – Consolidate destinations into the global rail with right-click split panes and keyboard shortcuts (`⌘K`, `⌘B`, `⌘⇧S`).\n2. **Per-agent workspace & projects** – Sync sidebar projects with `projects.db` so folder-backed chats automatically inherit Git, file tools, and agent settings.\n3. **Classic recovery & parity** – Keep one-toggle recovery to Classic under **Settings → Appearance → Advanced** with zero data migration risk.";

const FOLLOW_UP: &str = "The launch checklist lives in the repo:\n\n```bash\ncat docs/launch/q4-checklist.md | head -20\n```\n\n## Risks\n\n- Migration of pinned chats\n- 中文輸入法在 composer 的相容性\n\n| Area | Owner | Status | Done |\n|:---|:---|:---|---:|\n| Global rail | Mika | **Shipped** | 100% |\n| Split panes | Jo | In review | 80% |\n| `projects.db` sync | 小林 | Blocked on the migration script | 35% |";

/// The conversation screen: a finished turn, a tool call, and a second reply with rich blocks.
pub fn conversation(running: bool) -> Vec<Update> {
    let mut t = Transcript::new();
    t.push_user("Outline the 3 key milestones for the Q4 desktop workspace launch.");
    t.apply_event("message.start", &json!({}));
    t.apply_event("message.delta", &json!({"text": REPLY}));
    t.apply_event("message.complete", &json!({"status": "complete"}));
    t.push_user("Where is the checklist?");
    t.apply_event("message.start", &json!({}));
    t.apply_event("reasoning.delta", &json!({"text": "The checklist is tracked under docs/launch; read it before answering."}));
    t.apply_event("tool.start", &json!({"tool_id": "t1", "name": "read_file", "context": "docs/launch/q4-checklist.md"}));
    t.apply_event(
        "tool.complete",
        &json!({"tool_id": "t1", "name": "read_file", "result_text": "# Q4 checklist\n- [x] Rail\n- [ ] Splits\n- [ ] Recovery toggle", "duration_s": 0.2}),
    );
    t.apply_event("message.delta", &json!({"text": FOLLOW_UP}));
    if running {
        t.apply_event("subagent.start", &json!({"goal": "Check which milestones slipped", "task_count": 2, "task_index": 0, "subagent_id": "sa1"}));
        t.apply_event(
            "subagent.complete",
            &json!({"goal": "Check which milestones slipped", "task_count": 2, "task_index": 0, "subagent_id": "sa1", "status": "completed", "summary": "Split panes slipped one sprint; the rail shipped on time.", "duration_seconds": 14.0}),
        );
        t.apply_event("subagent.start", &json!({"goal": "Summarise open review threads", "task_count": 2, "task_index": 1, "subagent_id": "sa2"}));
        t.apply_event("subagent.tool", &json!({"goal": "Summarise open review threads", "task_count": 2, "task_index": 1, "subagent_id": "sa2", "tool_name": "web_search", "tool_preview": "split panes review"}));
        t.apply_event("tool.start", &json!({"tool_id": "t2", "name": "run_command", "context": "git log --oneline -5"}));
    } else {
        t.apply_event("message.complete", &json!({"status": "complete"}));
    }
    // Spread the turn over time the way a live one is, so the folded work reads "Worked for 21s".
    let base = now_secs() - 60.0;
    for (i, item) in t.items.iter_mut().enumerate() {
        item.timestamp = base + i as f64 * 7.0;
    }
    vec![
        Update::Phase(Phase::Online),
        Update::Connection { url: "http://hermes.local:9120".into(), user: "admin".into(), version: "1.0.3".into() },
        agents(),
        Update::Sessions(sessions()),
        models(),
        Update::Session(SessionView {
            id: "s-now".into(),
            title: "Outline the 3 key milestones for the Q4 desktop workspace launch".into(),
            model: "claude-sonnet-4.5".into(),
            workspace: "m1".into(),
            running,
            loading: false,
            status: if running { "Running git log…".into() } else { String::new() },
            omitted: 0,
            reasoning: "medium".into(),
            cwd: "/home/ubuntu/workspace/m1".into(),
            fast: false,
        }),
        Update::Items(t.items),
        Update::Prompt(None),
        Update::Usage(Some(crate::protocol::Usage {
            context_used: 46_200,
            context_max: 200_000,
            context_percent: 23.1,
            input: 41_800,
            output: 4_400,
            total: 46_200,
            calls: 6,
            compressions: 0,
            cost_usd: Some(0.21),
        })),
    ]
}

/// A message that carried a file, and a reply that hands one over.
pub fn files() -> Vec<Update> {
    let mut t = Transcript::new();
    t.load_history(&[
        json!({"role": "user", "text": "@file:/home/ubuntu/.hermes/attachments/web-4d2c-Hermes-Agent-Apify.md\n\n幫我評估一下在這台主機上部署全自動方案的可行性，先做本機環境檢查與網路搜索研究就好，並給我評估報告\n\n--- Attached Context ---\n\n📄 @file:/home/ubuntu/.hermes/attachments/web-4d2c-Hermes-Agent-Apify.md (15110 tokens)\n```markdown\n# 用 Hermes Agent 在 Apify 上架賺錢\n| 步驟 | 把關模式 |\n|---|---|\n```", "row_id": 3, "timestamp": now_secs() - 3000.0}),
        json!({"role": "assistant", "text": "評估報告完成，全文在這裡：\n\nMEDIA:/home/ubuntu/.hermes/reports/apify-factory-feasibility-2026-12-11.md\n\n## 先說結論\n\n**技術可行（8/10），但商業與安全上不建議直接全自動（綜合 4/10）。** 建議先做 2–4 週的「把關模式」單一 Actor PoC。", "timestamp": now_secs() - 60.0}),
    ]);
    vec![
        Update::Phase(Phase::Online),
        Update::Connection { url: "http://hermes.local:9120".into(), user: "admin".into(), version: "1.0.3".into() },
        agents(),
        Update::Sessions(sessions()),
        models(),
        Update::Session(SessionView {
            id: "s-files".into(),
            title: "評估本機部署全自動方案可行性".into(),
            model: "glm-5.3-flash".into(),
            workspace: "workspace".into(),
            reasoning: "medium".into(),
            ..Default::default()
        }),
        Update::Items(t.items),
        Update::Prompt(None),
    ]
}

/// Pictures both ways: one the person sent, one the agent hands over.
pub fn media() -> Vec<Update> {
    let mut t = Transcript::new();
    t.load_history(&[
        json!({"role": "user", "text": "這張是我們的新 logo，幫我配一張頭像\n\n[Image attached: /home/ubuntu/.hermes/uploads/IMG_2400.png]\n[screenshot]", "timestamp": now_secs() - 300.0}),
        json!({"role": "assistant", "text": "這是我的照片喔～\n\nMEDIA:/home/ubuntu/.hermes/assets/avatar.png", "timestamp": now_secs() - 240.0}),
    ]);
    vec![
        Update::Phase(Phase::Online),
        agents(),
        Update::Sessions(sessions()),
        models(),
        Update::Session(SessionView {
            id: "s-media".into(),
            title: "傳你的照片給我".into(),
            model: "claude-sonnet-4.5".into(),
            workspace: "workspace".into(),
            ..Default::default()
        }),
        Update::Items(t.items),
        Update::Prompt(None),
    ]
}

/// The report a preview shows in the demo.
pub const PREVIEW_REPORT: &str = "# Apify 全自動方案可行性評估\n\n## 先說結論\n\n**技術可行（8/10），但商業與安全上不建議直接全自動（綜合 4/10）。**\n\n| 面向 | 分數 | 說明 |\n|:---|---:|:---|\n| 技術 | 8 | ARM64 主機、Node 與 Chromium 都可用 |\n| 商業 | 3 | 尚未驗證有人付費 |\n| 安全 | 4 | 自動上架需要收款與身分資料 |\n\n## 建議\n\n1. 先做 2–4 週的把關模式\n2. 單一 Actor PoC\n3. 有付費證據再逐步開啟自動化\n";

/// A running turn with its task list and a prompt waiting behind it.
pub fn busy() -> Vec<Update> {
    let todo =
        |id: &str, content: &str, status: &str, depth: usize| crate::protocol::Todo { id: id.into(), content: content.into(), status: status.into(), depth };
    let mut updates = conversation(true);
    updates.push(Update::Todos(vec![
        todo("1", "Read the launch checklist", "completed", 0),
        todo("2", "Check which milestones slipped", "completed", 0),
        todo("3", "Summarise open review threads", "in_progress", 0),
        todo("4", "Split panes thread", "in_progress", 1),
        todo("5", "Draft the status update", "pending", 0),
    ]));
    updates.push(Update::Queue(vec![crate::protocol::Queued {
        admission_id: "q1".into(),
        text: "Also flag anything blocked on the migration script".into(),
        steering: false,
    }]));
    updates
}

/// A new chat: nothing sent yet.
pub fn new_chat() -> Vec<Update> {
    vec![
        Update::Phase(Phase::Online),
        Update::Connection { url: "http://hermes.local:9120".into(), user: "admin".into(), version: "1.0.3".into() },
        agents(),
        Update::Sessions(sessions()),
        models(),
        Update::Session(SessionView { model: "claude-sonnet-4.5".into(), workspace: "m1".into(), ..Default::default() }),
        Update::Items(Vec::new()),
        Update::Prompt(None),
    ]
}

/// The conversation with the agent waiting on an approval.
pub fn approval() -> Vec<Update> {
    let mut updates = conversation(true);
    updates.push(Update::Prompt(Some(Prompt {
        clarify: false,
        prompt_id: "p1".into(),
        generation: 1,
        title: "Remove the stale build output before packaging".into(),
        body: "rm -rf target/release/apk".into(),
        choices: vec!["once".into(), "session".into(), "always".into(), "deny".into()],
        request_id: None,
    })));
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ItemKind;

    #[test]
    fn demo_conversation_is_well_formed() {
        let updates = conversation(false);
        let items = updates.iter().find_map(|u| if let Update::Items(items) = u { Some(items.clone()) } else { None }).unwrap();
        let kinds: Vec<ItemKind> = items.iter().map(|i| i.kind).collect();
        assert_eq!(kinds, vec![ItemKind::User, ItemKind::Assistant, ItemKind::User, ItemKind::Thinking, ItemKind::Tool, ItemKind::Assistant]);
        assert!(items.iter().all(|i| !i.streaming));
        assert!(new_chat().iter().any(|u| matches!(u, Update::Items(items) if items.is_empty())));
        assert!(matches!(approval().last(), Some(Update::Prompt(Some(_)))));
    }
}
